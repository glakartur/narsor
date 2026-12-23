//! The check, build and publication flow of a runtime's image that
//! `narsor-cli`, the TUI and `narsor-web` share (U8). Only this module
//! publishes a record. A [`TaskImageFlow`] is for one runtime; a frontend
//! has one for each ([`TaskImageFlow::for_runtime`]), and every error names
//! its runtime.
//!
//! ```text
//! status   GET record + target ─► effective target (KTD2)
//! check    status ─► baseline.json ─► narsor-controller local image check ─► state
//! build    status ─► place ─► baseline.json ─► narsor-controller local image build
//!          ─► publish_pending
//! publish  state.pending_publication ─► PUT (expected_generation, KTD10)
//!          ok: clear it, baseline = the new record; 409: drop it, check again
//! ```
//!
//! The work runs behind three narrow seams, so the flow is tested with
//! doubles: [`TaskImageServer`] (the owner API, implemented for
//! [`ApiClient`]), [`ImageController`] (the one-shot `narsor-controller`,
//! implemented by [`ControllerProcess`]) and [`DockerDaemon`] (this
//! computer's Docker daemon id, implemented by [`LocalDocker`]). The state
//! lives in [`TaskImageStateStore`]; the one-shot controller writes it, this
//! flow reads it and changes only the publication and the skips.

use std::ffi::OsString;
use std::fmt;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use futures::future::BoxFuture;
use narsor_protocol::controller::{
    docker_does_not_answer, ImageCapability, ImageUser, PublishTaskImageRequest,
    PublishedTaskImage, RuntimeKind, TaskActionId, TaskImageReference, TaskImageStatus,
    TaskSummary, TASK_IMAGE_GENERATION_CONFLICT_CODE, TASK_IMAGE_INVALID_CODE,
};
use narsor_shared::api_error::ClientError;
use narsor_shared::config::local_controller::{self, ContainerEngine};
use narsor_shared::config::Resolved;
use narsor_shared::task_image_state::{
    PendingPublication, TaskImageState, TaskImageStateError, TaskImageStateStore, EXIT_OLD_RUNTIME,
};
use serde::Deserialize;
use tokio::sync::OnceCell;

use crate::api::launch::sibling_executable;
use crate::api::ApiClient;

pub mod text;

#[cfg(any(test, feature = "test-support"))]
pub mod testing;

/// The binary that checks and builds the task image.
pub const CONTROLLER_BINARY: &str = "narsor-controller";

// ---------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------

/// Whether a failure is the caller's mistake (a usage error) or not.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskImageErrorKind {
    /// The request or a setting is wrong; nothing ran.
    Usage,
    /// Something failed: the server, the controller, Docker, the state.
    Failure,
    /// The catalogue still has the `runtime.yaml` of an older version, which
    /// stops the checks of every runtime alike.
    OldRuntime,
}

/// Why a step of the flow failed, in words for the user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskImageError {
    pub kind: TaskImageErrorKind,
    pub message: String,
}

impl TaskImageError {
    pub fn usage(message: impl Into<String>) -> Self {
        Self {
            kind: TaskImageErrorKind::Usage,
            message: message.into(),
        }
    }

    pub fn failure(message: impl Into<String>) -> Self {
        Self {
            kind: TaskImageErrorKind::Failure,
            message: message.into(),
        }
    }

    fn server(context: &str, error: ClientError) -> Self {
        Self::failure(format!("{context}: {error}"))
    }

    fn state(error: TaskImageStateError) -> Self {
        Self::failure(format!("image state: {error}"))
    }

    /// The same error, with the runtime it is about.
    fn about(mut self, runtime: RuntimeKind) -> Self {
        self.message = format!("{}: {}", runtime.definition_name(), self.message);
        self
    }
}

impl fmt::Display for TaskImageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for TaskImageError {}

pub type Result<T> = std::result::Result<T, TaskImageError>;

// ---------------------------------------------------------------------
// Seams
// ---------------------------------------------------------------------

/// The owner API routes the flow uses: [`ApiClient`] in the programs, a
/// double in tests.
pub trait TaskImageServer: Send + Sync {
    /// `GET` of the record of `runtime`: the published record and the
    /// target.
    fn task_image(
        &self,
        runtime: RuntimeKind,
    ) -> BoxFuture<'_, std::result::Result<TaskImageStatus, ClientError>>;

    /// `PUT` of the record of `runtime`.
    fn publish_task_image<'a>(
        &'a self,
        runtime: RuntimeKind,
        request: &'a PublishTaskImageRequest,
    ) -> BoxFuture<'a, std::result::Result<PublishedTaskImage, ClientError>>;

    /// The owner's tasks that are not archived.
    fn active_tasks(&self) -> BoxFuture<'_, std::result::Result<Vec<TaskSummary>, ClientError>>;
}

impl TaskImageServer for ApiClient {
    fn task_image(
        &self,
        runtime: RuntimeKind,
    ) -> BoxFuture<'_, std::result::Result<TaskImageStatus, ClientError>> {
        Box::pin(ApiClient::task_image(self, runtime))
    }

    fn publish_task_image<'a>(
        &'a self,
        runtime: RuntimeKind,
        request: &'a PublishTaskImageRequest,
    ) -> BoxFuture<'a, std::result::Result<PublishedTaskImage, ClientError>> {
        Box::pin(ApiClient::publish_task_image(self, runtime, request))
    }

    fn active_tasks(&self) -> BoxFuture<'_, std::result::Result<Vec<TaskSummary>, ClientError>> {
        Box::pin(async move {
            self.control_tasks_archived(false)
                .await
                .map(|list| list.tasks)
        })
    }
}

/// Where a build must put the image.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImagePlace {
    /// This computer's container engine `engine`.
    Local { engine: ContainerEngine },
    /// A registry, below `prefix`. Without one only a build that keeps the
    /// published image can run.
    Registry { prefix: Option<String> },
}

/// What an image is for: its place and the user it runs as.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageFor {
    pub place: ImagePlace,
    /// The user the image gets a passwd entry for.
    pub user: ImageUser,
}

impl ImageFor {
    fn args(&self) -> Vec<OsString> {
        let mut args: Vec<OsString> = vec!["--user".into(), self.user.to_string().into()];
        match &self.place {
            ImagePlace::Local { engine } => args.extend([
                "--target".into(),
                "local".into(),
                "--engine".into(),
                engine.as_str().into(),
            ]),
            ImagePlace::Registry { prefix } => {
                args.extend(["--target".into(), "registry".into()]);
                if let Some(prefix) = prefix {
                    args.extend(["--push".into(), prefix.into()]);
                }
            }
        }
        args
    }
}

/// One `narsor-controller local image check`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckCommand {
    pub state_root: PathBuf,
    /// The published record to compare against.
    pub baseline: PathBuf,
    pub runtime: RuntimeKind,
    /// The definition file; `None`: the controller's default.
    pub definition: Option<PathBuf>,
    /// What a build would be for, so the check knows whether one is needed;
    /// `None` while the controller of the instance is not known.
    pub image_for: Option<ImageFor>,
    /// "Check now": ignores the interval, runs and accepts changed catalog
    /// set scripts.
    pub manual: bool,
    /// Seconds between automatic checks; `None` is `off`.
    pub interval: Option<u64>,
}

impl CheckCommand {
    /// The controller's arguments.
    pub fn args(&self) -> Vec<OsString> {
        let mut args = vec![
            "local".into(),
            "image".into(),
            "check".into(),
            "--runtime".into(),
            self.runtime.as_str().into(),
            "--state-root".into(),
            self.state_root.clone().into(),
            "--baseline".into(),
            self.baseline.clone().into(),
            "--interval".into(),
            match self.interval {
                Some(seconds) => seconds.to_string().into(),
                None => "off".into(),
            },
        ];
        if let Some(definition) = &self.definition {
            args.extend(["--definition".into(), definition.clone().into()]);
        }
        if let Some(image_for) = &self.image_for {
            args.extend(image_for.args());
        }
        if self.manual {
            args.push("--manual".into());
        }
        args
    }
}

/// One `narsor-controller local image build`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuildCommand {
    pub state_root: PathBuf,
    /// The published record the build replaces.
    pub baseline: PathBuf,
    pub runtime: RuntimeKind,
    /// The definition file; `None`: the controller's default.
    pub definition: Option<PathBuf>,
    pub image_for: ImageFor,
}

impl BuildCommand {
    /// The controller's arguments.
    pub fn args(&self) -> Vec<OsString> {
        let mut args: Vec<OsString> = vec![
            "local".into(),
            "image".into(),
            "build".into(),
            "--runtime".into(),
            self.runtime.as_str().into(),
            "--state-root".into(),
            self.state_root.clone().into(),
            "--baseline".into(),
            self.baseline.clone().into(),
        ];
        if let Some(definition) = &self.definition {
            args.extend(["--definition".into(), definition.clone().into()]);
        }
        args.extend(self.image_for.args());
        args
    }
}

/// What `local image check` printed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub struct CheckReport {
    /// `false` when the last check was still fresh.
    pub checked: bool,
    pub proposal: bool,
}

/// What `local image build` printed.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct BuildReport {
    /// A digest reference, or a local image id.
    pub image: String,
    pub pushed: bool,
}

/// The one-shot controller: [`ControllerProcess`] in the programs, a double
/// that writes the state in tests.
pub trait ImageController: Send + Sync {
    fn check<'a>(&'a self, command: &'a CheckCommand) -> BoxFuture<'a, Result<CheckReport>>;
    fn build<'a>(&'a self, command: &'a BuildCommand) -> BoxFuture<'a, Result<BuildReport>>;
}

/// Starts `narsor-controller` and reads its JSON summary from stdout.
/// Exit code 0 is done, 2 a usage error, [`EXIT_OLD_RUNTIME`] a check that
/// an old `runtime.yaml` stops, anything else a failure; the controller says
/// why on stderr.
#[derive(Debug, Clone)]
pub struct ControllerProcess {
    program: PathBuf,
    inherit_stderr: bool,
}

impl ControllerProcess {
    pub fn new(program: PathBuf) -> Self {
        Self {
            program,
            inherit_stderr: false,
        }
    }

    /// The `narsor-controller` installed next to this executable.
    pub fn sibling() -> Result<Self> {
        sibling_executable(CONTROLLER_BINARY)
            .map_err(|error| {
                TaskImageError::failure(format!("cannot look for {CONTROLLER_BINARY}: {error}"))
            })?
            .map(Self::new)
            .ok_or_else(|| {
                TaskImageError::failure(format!(
                    "{CONTROLLER_BINARY} is not installed next to this program; it checks and \
                     builds the images"
                ))
            })
    }

    /// Let the controller write its progress and warnings to this
    /// program's stderr (a terminal command), instead of keeping them for
    /// the error message (a TUI or a server).
    pub fn inherit_stderr(mut self) -> Self {
        self.inherit_stderr = true;
        self
    }

    async fn run<T: serde::de::DeserializeOwned>(&self, args: Vec<OsString>) -> Result<T> {
        let output = tokio::process::Command::new(&self.program)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(if self.inherit_stderr {
                Stdio::inherit()
            } else {
                Stdio::piped()
            })
            .kill_on_drop(true)
            .output()
            .await
            .map_err(|error| {
                TaskImageError::failure(format!("cannot run {}: {error}", self.program.display()))
            })?;
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        let said = |fallback: String| {
            if stderr.is_empty() {
                fallback
            } else {
                stderr.clone()
            }
        };
        match output.status.code() {
            Some(0) => {
                let stdout = String::from_utf8_lossy(&output.stdout);
                let line = stdout.lines().rev().find(|line| !line.trim().is_empty());
                serde_json::from_str(line.unwrap_or_default()).map_err(|error| {
                    TaskImageError::failure(format!(
                        "{CONTROLLER_BINARY} printed no summary that can be read: {error}"
                    ))
                })
            }
            Some(2) => Err(TaskImageError::usage(said(format!(
                "{CONTROLLER_BINARY} refused the request"
            )))),
            Some(EXIT_OLD_RUNTIME) => Err(TaskImageError {
                kind: TaskImageErrorKind::OldRuntime,
                message: said("the runtime.yaml of an older version must be moved first".into()),
            }),
            _ => Err(TaskImageError::failure(said(format!(
                "{CONTROLLER_BINARY} ended with {}",
                output.status
            )))),
        }
    }
}

impl ImageController for ControllerProcess {
    fn check<'a>(&'a self, command: &'a CheckCommand) -> BoxFuture<'a, Result<CheckReport>> {
        Box::pin(self.run(command.args()))
    }

    fn build<'a>(&'a self, command: &'a BuildCommand) -> BoxFuture<'a, Result<BuildReport>> {
        Box::pin(self.run(command.args()))
    }
}

/// This computer's container engines: [`LocalDocker`] in the programs.
pub trait DockerDaemon: Send + Sync {
    /// The daemon id of each engine that answers here: Docker's
    /// (`docker info`) and the Podman image store's. Empty when neither is
    /// available.
    fn daemon_ids(&self) -> BoxFuture<'_, Vec<String>>;
}

/// How long `info` may take before an engine counts as not available.
const DOCKER_INFO_TIMEOUT: Duration = Duration::from_secs(10);

/// The `docker` and `podman` CLIs on this computer.
#[derive(Debug, Clone, Copy, Default)]
pub struct LocalDocker;

impl DockerDaemon for LocalDocker {
    fn daemon_ids(&self) -> BoxFuture<'_, Vec<String>> {
        Box::pin(async {
            let (docker, podman) = tokio::join!(
                engine_info("docker", "{{.ID}}"),
                engine_info("podman", local_controller::PODMAN_IDENTITY_FORMAT),
            );
            let podman = podman.and_then(|identity| {
                let machine_id = std::fs::read_to_string(local_controller::MACHINE_ID_FILE).ok()?;
                local_controller::podman_daemon_id(&machine_id, &identity)
            });
            docker.into_iter().chain(podman).collect()
        })
    }
}

/// What `<program> info --format <format>` printed; `None` when the engine
/// is missing, fails or does not answer in time.
async fn engine_info(program: &str, format: &str) -> Option<String> {
    // A hung engine must not block the flow: give up after a while, and
    // `kill_on_drop` ends the process.
    let info = tokio::process::Command::new(program)
        .args(["info", "--format", format])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .output();
    let output = tokio::time::timeout(DOCKER_INFO_TIMEOUT, info)
        .await
        .ok()?
        .ok()?;
    let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
    (output.status.success() && !text.is_empty()).then_some(text)
}

// ---------------------------------------------------------------------
// What the flow reports
// ---------------------------------------------------------------------

/// Where a new build must go, from the controller's capability and this
/// computer's Docker daemon (KTD2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PublicationTarget {
    /// The controller runs no image (process mode): nothing to check,
    /// build or publish.
    None,
    /// No controller has reported yet, or it reported a kind this client
    /// does not know.
    Unknown,
    /// The controller uses this computer's Docker daemon: publish a local
    /// image id.
    Local {
        user: ImageUser,
        /// The engine of this computer whose daemon is the controller's.
        engine: ContainerEngine,
    },
    /// The controller runs images from a registry: push and publish a
    /// digest reference.
    Registry { user: ImageUser },
    /// The controller reports that its Docker daemon does not answer: a
    /// build is refused until it answers again.
    DockerNotAnswering,
}

impl PublicationTarget {
    /// The target of `capability` for a client whose Docker daemon is
    /// `local_daemon` (`None`: no Docker here). A controller whose Docker
    /// does not answer (`docker_answers`, see [`docker_does_not_answer`])
    /// gives [`Self::DockerNotAnswering`] unless it runs no image.
    pub fn resolve(
        capability: Option<&ImageCapability>,
        docker_answers: Option<bool>,
        local_daemon: Option<&str>,
    ) -> Self {
        match capability {
            Some(ImageCapability::None) => Self::None,
            _ if docker_does_not_answer(docker_answers) => Self::DockerNotAnswering,
            None | Some(ImageCapability::Unrecognized) => Self::Unknown,
            Some(ImageCapability::Docker { daemon_id, user }) => {
                if local_daemon == Some(daemon_id.as_str()) {
                    Self::Local {
                        user: *user,
                        engine: ContainerEngine::of_daemon_id(daemon_id),
                    }
                } else {
                    Self::Registry { user: *user }
                }
            }
            Some(ImageCapability::Registry { user }) => Self::Registry { user: *user },
        }
    }
}

/// The published record, the target and the local state, together.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskImageOverview {
    pub record: Option<PublishedTaskImage>,
    pub target: PublicationTarget,
    pub state: TaskImageState,
}

impl TaskImageOverview {
    /// Whether the instance uses the runtime: `false` when the last check
    /// found no definition file and nothing is published. A frontend then
    /// shows nothing about it.
    pub fn is_defined(&self) -> bool {
        self.record.is_some() || !self.state.not_defined
    }

    /// Whether the user has something to decide: a proposal, or a build
    /// waiting for publication. Never for the target `none`.
    pub fn needs_attention(&self) -> bool {
        self.target != PublicationTarget::None
            && (self.state.needs_proposal() || self.state.pending_publication.is_some())
    }
}

/// What [`TaskImageFlow::check`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckOutcome {
    pub overview: TaskImageOverview,
    /// `None` when no check was started (the target is `none`).
    pub report: Option<CheckReport>,
}

/// What a publication did.
#[derive(Debug, Clone, PartialEq)]
pub enum PublishOutcome {
    /// No build waits for publication.
    NothingWaiting,
    /// The server stored `record`. `stale_tasks` are the owner's tasks
    /// that can refresh their environment now and are outdated
    /// ([`stale_tasks_of`]), or why they could not be listed; always empty
    /// for the automations' image, which no task runs.
    Published {
        record: Box<PublishedTaskImage>,
        stale_tasks: Result<Vec<TaskSummary>>,
    },
    /// Another record was published after the build's baseline (KTD10):
    /// the build was dropped and a new check is needed.
    Stale,
}

/// What [`TaskImageFlow::build`] did: the build, then its publication.
#[derive(Debug, Clone, PartialEq)]
pub struct BuildOutcome {
    pub report: BuildReport,
    /// A failure here keeps the build waiting for publication.
    pub publication: Result<PublishOutcome>,
}

/// The frontend's image settings.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TaskImageSettings {
    /// Seconds between automatic checks (`client.image.check_interval`);
    /// `None` is `off`.
    pub check_interval: Option<u64>,
    /// The registry prefix (`client.image.registry`).
    pub registry: Option<String>,
    /// The definition file to use; `None`: the controller's default.
    pub definition: Option<PathBuf>,
}

impl TaskImageSettings {
    /// The settings of `client.image` in `config`.
    pub fn from_config(config: &Resolved) -> Self {
        Self {
            check_interval: config.image_check_interval(),
            registry: config.image_registry().map(str::to_string),
            definition: None,
        }
    }
}

/// Whether the server lets the owner refresh `task`'s environment now
/// (stopped, interrupted, or queued without a slot): its own offer.
fn refresh_offered(task: &TaskSummary) -> bool {
    task.actions
        .iter()
        .flatten()
        .any(|offer| offer.id == TaskActionId::RefreshEnvironment && offer.available)
}

/// The tasks of `tasks` that can refresh their environment now and are
/// outdated: they run another image than `record`, or get other secrets or
/// host files because of it ([`TaskImageAccess::is_outdated`]). Tasks without
/// an image are not listed.
///
/// [`TaskImageAccess::is_outdated`]: narsor_protocol::controller::TaskImageAccess::is_outdated
pub fn stale_tasks_of(tasks: Vec<TaskSummary>, record: &PublishedTaskImage) -> Vec<TaskSummary> {
    let Some(published) = record.record.image.as_str() else {
        return Vec::new();
    };
    tasks
        .into_iter()
        .filter(|task| {
            task.task_image.as_deref().is_some_and(|image| {
                image != published
                    || task
                        .task_image_access
                        .as_ref()
                        .is_some_and(|access| access.is_outdated(&record.record))
            })
        })
        .filter(refresh_offered)
        .collect()
}

/// "Skip these versions": hides the visible findings until another value
/// shows up. Needs no server.
pub async fn skip(store: &TaskImageStateStore, runtime: RuntimeKind) -> Result<TaskImageState> {
    let store = store.clone();
    blocking(move || store.update(TaskImageState::skip_visible_findings))
        .await
        .map_err(|error| error.about(runtime))
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> std::result::Result<T, TaskImageStateError> + Send + 'static,
) -> Result<T> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|error| TaskImageError::failure(format!("image state: {error}")))?
        .map_err(TaskImageError::state)
}

// ---------------------------------------------------------------------
// The flow
// ---------------------------------------------------------------------

/// What the server says about the image of a runtime.
struct Remote {
    record: Option<PublishedTaskImage>,
    target: PublicationTarget,
    /// The target without regard to whether the controller's Docker answers:
    /// a publication that builds no image does not need it.
    lasting_target: PublicationTarget,
}

/// The engine whose daemon id the controller's Docker-mode capability
/// names; Docker for any other capability.
fn capability_engine(capability: Option<&ImageCapability>) -> ContainerEngine {
    match capability {
        Some(ImageCapability::Docker { daemon_id, .. }) => ContainerEngine::of_daemon_id(daemon_id),
        _ => ContainerEngine::Docker,
    }
}

impl Remote {
    fn of(status: TaskImageStatus, local_daemon: Option<&str>) -> Self {
        let capability = status.target.as_ref();
        let target = PublicationTarget::resolve(capability, status.docker_answers, local_daemon);
        let lasting_target = match PublicationTarget::resolve(capability, None, local_daemon) {
            // With no Docker here the daemons cannot be compared. An image
            // published from the controller's own daemon is still there.
            PublicationTarget::Registry { user }
                if local_daemon.is_none()
                    && published_locally(capability, status.record.as_ref()) =>
            {
                PublicationTarget::Local {
                    user,
                    engine: capability_engine(capability),
                }
            }
            lasting => lasting,
        };
        Self {
            record: status.record,
            target,
            lasting_target,
        }
    }
}

/// Whether `record` is a local image of the Docker daemon of the controller.
fn published_locally(
    capability: Option<&ImageCapability>,
    record: Option<&PublishedTaskImage>,
) -> bool {
    match (capability, record.map(|record| &record.record.image)) {
        (
            Some(ImageCapability::Docker { daemon_id: own, .. }),
            Some(TaskImageReference::Local { daemon_id, .. }),
        ) => own == daemon_id,
        _ => false,
    }
}

/// The check, build and publication flow of one runtime.
#[derive(Clone)]
pub struct TaskImageFlow {
    server: Arc<dyn TaskImageServer>,
    controller: Arc<dyn ImageController>,
    docker: Arc<dyn DockerDaemon>,
    /// The daemon ids of this computer's engines, once they were read.
    daemon_ids: Arc<OnceCell<Vec<String>>>,
    state_root: PathBuf,
    /// The runtime whose image the flow checks, builds and publishes.
    runtime: RuntimeKind,
    store: TaskImageStateStore,
    settings: TaskImageSettings,
}

impl TaskImageFlow {
    /// The flow of `runtime` for the state below `state_root`
    /// (`server.state`).
    pub fn new(
        runtime: RuntimeKind,
        server: Arc<dyn TaskImageServer>,
        controller: Arc<dyn ImageController>,
        docker: Arc<dyn DockerDaemon>,
        state_root: impl Into<PathBuf>,
        settings: TaskImageSettings,
    ) -> Self {
        let state_root = state_root.into();
        Self {
            store: TaskImageStateStore::new(&state_root, runtime),
            runtime,
            server,
            controller,
            docker,
            daemon_ids: Arc::default(),
            state_root,
            settings,
        }
    }

    /// The flow of `runtime` in a program on this computer: the
    /// `narsor-controller` next to it and the local `docker`.
    pub fn local(
        runtime: RuntimeKind,
        server: Arc<dyn TaskImageServer>,
        state_root: impl Into<PathBuf>,
        settings: TaskImageSettings,
    ) -> Result<Self> {
        let controller = Arc::new(ControllerProcess::sibling()?);
        Ok(Self::new(
            runtime,
            server,
            controller,
            Arc::new(LocalDocker),
            state_root,
            settings,
        ))
    }

    /// The same flow for `runtime`, with its own state and its default
    /// definition file.
    pub fn for_runtime(&self, runtime: RuntimeKind) -> Self {
        let mut flow = self.clone();
        flow.runtime = runtime;
        flow.store = TaskImageStateStore::new(&self.state_root, runtime);
        flow.settings.definition = None;
        flow
    }

    /// The runtime the flow is for.
    pub fn runtime(&self) -> RuntimeKind {
        self.runtime
    }

    /// The same flow with another definition file.
    pub fn with_definition(mut self, definition: PathBuf) -> Self {
        self.settings.definition = Some(definition);
        self
    }

    pub fn store(&self) -> &TaskImageStateStore {
        &self.store
    }

    /// The local state, read without the lock.
    pub async fn state(&self) -> Result<TaskImageState> {
        let store = self.store.clone();
        blocking(move || store.read()).await
    }

    /// The published record and the effective target.
    async fn remote(&self) -> Result<Remote> {
        let status = self
            .server
            .task_image(self.runtime)
            .await
            .map_err(|error| TaskImageError::server("cannot read the published image", error))?;
        let local = match &status.target {
            Some(ImageCapability::Docker { daemon_id, .. }) => self.local_daemon(daemon_id).await,
            _ => None,
        };
        Ok(Remote::of(status, local.as_deref()))
    }

    /// The registry prefix of a build: `push`, else the one of the last
    /// pushed build, else `client.image.registry`.
    fn prefix(&self, push: Option<String>, state: &TaskImageState) -> Option<String> {
        push.or_else(|| state.registry_prefix.clone())
            .or_else(|| self.settings.registry.clone())
    }

    /// What a build for `target` is for; `None` when that is not known.
    fn image_for(
        &self,
        target: &PublicationTarget,
        push: Option<String>,
        state: &TaskImageState,
    ) -> Option<ImageFor> {
        let (place, user) = match (target, push) {
            (PublicationTarget::Local { user, engine }, None) => {
                (ImagePlace::Local { engine: *engine }, *user)
            }
            (PublicationTarget::Local { user, .. }, prefix @ Some(_)) => {
                (ImagePlace::Registry { prefix }, *user)
            }
            (PublicationTarget::Registry { user }, push) => {
                let prefix = self.prefix(push, state);
                (ImagePlace::Registry { prefix }, *user)
            }
            _ => return None,
        };
        Some(ImageFor { place, user })
    }

    /// The daemon id of this computer to compare with the controller's
    /// `wanted`: that id when one of this computer's engines has it, else
    /// any local one. The ids are read once, and again while none answers.
    async fn local_daemon(&self, wanted: &str) -> Option<String> {
        let ids = self
            .daemon_ids
            .get_or_try_init(|| async {
                let ids = self.docker.daemon_ids().await;
                if ids.is_empty() {
                    Err(())
                } else {
                    Ok(ids)
                }
            })
            .await
            .ok()?;
        ids.iter()
            .find(|id| *id == wanted)
            .or_else(|| ids.first())
            .cloned()
    }

    async fn overview(
        &self,
        record: Option<PublishedTaskImage>,
        target: PublicationTarget,
    ) -> Result<TaskImageOverview> {
        Ok(TaskImageOverview {
            record,
            target,
            state: self.state().await?,
        })
    }

    /// The published record, the effective target and the local state.
    pub async fn status(&self) -> Result<TaskImageOverview> {
        self.named(async {
            let remote = self.remote().await?;
            self.overview(remote.record, remote.target).await
        })
        .await
    }

    /// `work`, with the runtime named in its error.
    async fn named<T>(&self, work: impl std::future::Future<Output = Result<T>>) -> Result<T> {
        work.await.map_err(|error| error.about(self.runtime))
    }

    async fn write_baseline(&self, record: Option<&PublishedTaskImage>) -> Result<PathBuf> {
        let store = self.store.clone();
        let record = record.cloned();
        blocking(move || store.write_baseline(record.as_ref())).await?;
        Ok(self.store.paths().baseline_file())
    }

    /// Checks the image against the published record. `manual` is "Check
    /// now": it ignores the interval and accepts changed scripts and new
    /// secrets of catalog sets. Nothing runs for the target `none`.
    pub async fn check(&self, manual: bool) -> Result<CheckOutcome> {
        self.named(self.run_check(manual)).await
    }

    async fn run_check(&self, manual: bool) -> Result<CheckOutcome> {
        let Remote {
            record,
            target,
            lasting_target,
        } = self.remote().await?;
        let report = if target == PublicationTarget::None {
            None
        } else {
            let baseline = self.write_baseline(record.as_ref()).await?;
            let image_for = self.image_for(&lasting_target, None, &self.state().await?);
            let command = CheckCommand {
                state_root: self.state_root.clone(),
                baseline,
                runtime: self.runtime,
                definition: self.settings.definition.clone(),
                image_for,
                manual,
                interval: self.settings.check_interval,
            };
            Some(self.controller.check(&command).await?)
        };
        Ok(CheckOutcome {
            overview: self.overview(record, target).await?,
            report,
        })
    }

    /// Builds the image for the target and publishes it. `push` is an
    /// explicit registry prefix: it pushes even for a local target, and it
    /// wins over the recorded prefix and `client.image.registry`.
    ///
    /// When the last check says that no image must be built, neither the
    /// controller's Docker nor a registry prefix is needed. The one-shot
    /// controller decides it again, and refuses a build it cannot do.
    pub async fn build(&self, push: Option<String>) -> Result<BuildOutcome> {
        self.named(self.run_build(push)).await
    }

    async fn run_build(&self, push: Option<String>) -> Result<BuildOutcome> {
        let remote = self.remote().await?;
        let state = self.state().await?;
        let needs_no_image_build = state.needs_no_image_build();
        let target = if needs_no_image_build {
            &remote.lasting_target
        } else {
            &remote.target
        };
        let image_for =
            match (target, self.image_for(target, push, &state)) {
                (PublicationTarget::None, _) => {
                    return Err(TaskImageError::usage(
                        "the controller runs no image (process mode); there is nothing to build.",
                    ))
                }
                (PublicationTarget::DockerNotAnswering, _) => return Err(TaskImageError::failure(
                    "Docker on the controller does not answer; start Docker there and try again.",
                )),
                (_, None) => return Err(TaskImageError::failure(
                    "the controller of the instance has not said what image it runs; start it, \
                     wait for it to connect, and try again.",
                )),
                (_, Some(image_for)) => image_for,
            };
        if image_for.place == (ImagePlace::Registry { prefix: None }) && !needs_no_image_build {
            return Err(TaskImageError::usage(
                "the image must be pushed to a registry that the controller of the instance can \
                 pull from. Set `client.image.registry` (for example `registry.example/team`), \
                 or give --push.",
            ));
        }
        let baseline = self.write_baseline(remote.record.as_ref()).await?;
        let report = self
            .controller
            .build(&BuildCommand {
                state_root: self.state_root.clone(),
                baseline,
                runtime: self.runtime,
                definition: self.settings.definition.clone(),
                image_for,
            })
            .await?;
        let publication = self.publish_pending().await;
        Ok(BuildOutcome {
            report,
            publication,
        })
    }

    /// Publishes the build waiting for publication, if any, based on the
    /// generation it was built against. A newer record on the server drops
    /// it ([`PublishOutcome::Stale`]), and so does a server that finds the
    /// build itself not valid (an error); any other failure keeps it.
    pub async fn publish_pending(&self) -> Result<PublishOutcome> {
        self.named(self.send_pending()).await
    }

    async fn send_pending(&self) -> Result<PublishOutcome> {
        let state = self.state().await?;
        let Some(pending) = state.pending_publication else {
            return Ok(PublishOutcome::NothingWaiting);
        };
        let request = PublishTaskImageRequest {
            expected_generation: pending.baseline_generation,
            record: pending.record.clone(),
        };
        match self.server.publish_task_image(self.runtime, &request).await {
            Ok(published) => {
                let store = self.store.clone();
                let generation = published.generation;
                blocking(move || {
                    store.update(|state| {
                        if state.pending_publication.as_ref() == Some(&pending) {
                            state.pending_publication = None;
                        }
                        if let Some(check) = state.last_check.as_mut() {
                            check.baseline_generation = Some(generation);
                        }
                    })
                })
                .await?;
                self.write_baseline(Some(&published)).await?;
                let stale_tasks = self.stale_tasks(&published).await;
                Ok(PublishOutcome::Published {
                    record: Box::new(published),
                    stale_tasks,
                })
            }
            Err(ClientError::Refused { code, .. })
                if code == TASK_IMAGE_GENERATION_CONFLICT_CODE =>
            {
                self.drop_build(pending).await?;
                Ok(PublishOutcome::Stale)
            }
            // The same record is refused every time.
            Err(ClientError::Request { code, message }) if code == TASK_IMAGE_INVALID_CODE => {
                self.drop_build(pending).await?;
                Err(TaskImageError::failure(format!(
                    "the server refused the build, and it was dropped: {message}. Correct the \
                     cause and build again"
                )))
            }
            Err(error) => Err(TaskImageError::server("cannot publish the image", error)),
        }
    }

    /// Forgets the build `pending`, which can never be published; the next
    /// check runs at once.
    async fn drop_build(&self, pending: PendingPublication) -> Result<()> {
        let store = self.store.clone();
        blocking(move || {
            store.update(|state| {
                if state.pending_publication.as_ref() == Some(&pending) {
                    state.pending_publication = None;
                    state.last_check = None;
                }
            })
        })
        .await?;
        Ok(())
    }

    /// Whether a build waits for publication: also after a failed one, unless
    /// the server refused the build for good.
    pub async fn waits_for_publication(&self) -> bool {
        self.state()
            .await
            .is_ok_and(|state| state.pending_publication.is_some())
    }

    /// For a frontend at its start: publishes a build that waits for
    /// publication (the user confirmed it, but the frontend ended before
    /// it was sent). `None` when nothing waits; the server is not asked.
    pub async fn publish_pending_at_start(&self) -> Option<Result<PublishOutcome>> {
        match self.state().await {
            Ok(state) if state.pending_publication.is_none() => None,
            Ok(_) => Some(self.publish_pending().await),
            Err(error) => Some(Err(error.about(self.runtime))),
        }
    }

    /// The owner's tasks that `record` makes outdated ([`stale_tasks_of`]):
    /// none for the automations' image.
    async fn stale_tasks(&self, record: &PublishedTaskImage) -> Result<Vec<TaskSummary>> {
        if self.runtime != RuntimeKind::Runner {
            return Ok(Vec::new());
        }
        let tasks = self
            .server
            .active_tasks()
            .await
            .map_err(|error| TaskImageError::server("cannot list the tasks", error))?;
        Ok(stale_tasks_of(tasks, record))
    }
}

#[cfg(test)]
mod tests {
    use narsor_shared::task_image_state::Finding;

    use super::testing::*;
    use super::*;

    const USER: ImageUser = ImageUser {
        uid: 1001,
        gid: 1002,
    };

    fn harness(
        target: Option<ImageCapability>,
        local_daemon: Option<&str>,
        registry: Option<&str>,
    ) -> FlowHarness {
        let settings = TaskImageSettings {
            check_interval: Some(86_400),
            registry: registry.map(str::to_string),
            definition: None,
        };
        FlowHarness::new(target, local_daemon, settings)
    }

    #[test]
    fn the_target_follows_the_controller_and_this_computers_docker() {
        let docker = Some(docker("daemon-a", USER));
        let registry = Some(ImageCapability::Registry { user: USER });
        let local = PublicationTarget::Local {
            user: USER,
            engine: ContainerEngine::Docker,
        };
        let cases = [
            (None, None, Some("daemon-a"), PublicationTarget::Unknown),
            (
                Some(ImageCapability::None),
                None,
                None,
                PublicationTarget::None,
            ),
            (docker.clone(), None, Some("daemon-a"), local.clone()),
            // A controller whose Docker answers, or that does not say.
            (docker.clone(), Some(true), Some("daemon-a"), local),
            // Another daemon (a network VM), or no Docker here: push.
            (
                docker.clone(),
                None,
                Some("daemon-b"),
                PublicationTarget::Registry { user: USER },
            ),
            (
                docker.clone(),
                None,
                None,
                PublicationTarget::Registry { user: USER },
            ),
            (
                registry.clone(),
                None,
                Some("daemon-a"),
                PublicationTarget::Registry { user: USER },
            ),
            // Docker that does not answer wins over every other target but
            // the process mode.
            (
                docker,
                Some(false),
                Some("daemon-a"),
                PublicationTarget::DockerNotAnswering,
            ),
            (
                registry,
                Some(false),
                None,
                PublicationTarget::DockerNotAnswering,
            ),
            (
                None,
                Some(false),
                None,
                PublicationTarget::DockerNotAnswering,
            ),
            (
                Some(ImageCapability::None),
                Some(false),
                None,
                PublicationTarget::None,
            ),
        ];
        for (capability, answers, local, expected) in cases {
            assert_eq!(
                PublicationTarget::resolve(capability.as_ref(), answers, local),
                expected,
                "{capability:?} answering {answers:?} with {local:?}"
            );
        }
    }

    /// A computer with Docker and Podman publishes a local image to a
    /// controller on either of them, and pushes for any other daemon.
    #[tokio::test]
    async fn the_target_is_local_when_any_engine_here_is_the_controllers() {
        let podman = "podman-0123456789abcdef0123456789abcdef";
        let settings = || TaskImageSettings {
            check_interval: Some(86_400),
            registry: None,
            definition: None,
        };
        for (controller, expected) in [
            (
                podman,
                PublicationTarget::Local {
                    user: USER,
                    engine: ContainerEngine::Podman,
                },
            ),
            (
                "daemon-a",
                PublicationTarget::Local {
                    user: USER,
                    engine: ContainerEngine::Docker,
                },
            ),
            ("daemon-b", PublicationTarget::Registry { user: USER }),
        ] {
            let fx = FlowHarness::with_local_daemons(
                Some(docker(controller, USER)),
                &["daemon-a", podman],
                settings(),
            );

            let overview = fx.flow.status().await.unwrap();

            assert_eq!(overview.target, expected, "{controller}");
        }
    }

    /// The build goes to the engine whose daemon is the controller's, not
    /// to the engine the client's own configuration names.
    #[tokio::test]
    async fn a_local_build_uses_the_engine_of_the_controllers_daemon() {
        let podman = "podman-0123456789abcdef0123456789abcdef";
        let fx = FlowHarness::with_local_daemons(
            Some(docker(podman, USER)),
            &["daemon-a", podman],
            TaskImageSettings {
                check_interval: Some(86_400),
                registry: None,
                definition: None,
            },
        );

        fx.flow.build(None).await.expect("built");

        assert_eq!(
            fx.controller.builds()[0].image_for.place,
            ImagePlace::Local {
                engine: ContainerEngine::Podman
            }
        );
        let args: Vec<String> = fx.controller.builds()[0]
            .args()
            .iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        let engine = args
            .iter()
            .position(|arg| arg == "--engine")
            .expect("--engine");
        assert_eq!(args[engine + 1], "podman");
    }

    #[tokio::test]
    async fn a_build_is_refused_while_the_controllers_docker_does_not_answer() {
        let fx = harness(Some(docker("daemon-a", USER)), Some("daemon-a"), None);
        fx.server.set_docker_answers(Some(false));

        let error = fx
            .flow
            .build(None)
            .await
            .expect_err("Docker does not answer");

        assert_eq!(error.kind, TaskImageErrorKind::Failure);
        assert!(
            error
                .message
                .contains("Docker on the controller does not answer"),
            "{error}"
        );
        assert!(fx.controller.builds().is_empty());
        assert!(fx.server.publications.lock().unwrap().is_empty());
    }

    /// R15: a publication that keeps the published image goes through with
    /// no Docker on either side, and with no registry prefix.
    #[tokio::test]
    async fn a_build_that_keeps_the_published_image_needs_no_docker_and_no_prefix() {
        let local = TaskImageReference::Local {
            id: format!("sha256:{}", "a".repeat(64)),
            daemon_id: "daemon-a".into(),
        };
        let registry = ImageCapability::Registry { user: USER };
        for (target, published, answers, place) in [
            (
                docker("daemon-a", USER),
                local,
                Some(false),
                ImagePlace::Local {
                    engine: ContainerEngine::Docker,
                },
            ),
            (
                registry,
                registry_image('a'),
                None,
                ImagePlace::Registry { prefix: None },
            ),
        ] {
            let fx = harness(Some(target), None, None);
            fx.server.publish_directly(record(published, &[]));
            fx.server.set_docker_answers(answers);
            fx.controller.needs_no_image_build(true);
            fx.flow.check(false).await.expect("checked");

            fx.flow.build(None).await.expect("built");

            let expected = ImageFor { place, user: USER };
            assert_eq!(
                fx.controller.checks()[0].image_for.as_ref(),
                Some(&expected)
            );
            assert_eq!(fx.controller.builds()[0].image_for, expected);
            assert_eq!(fx.server.record().unwrap().generation, 2);
        }
    }

    #[tokio::test]
    async fn publishing_the_automation_image_touches_neither_the_runner_nor_a_task() {
        let fx = harness(Some(docker("daemon-a", USER)), Some("daemon-a"), None);
        *fx.server.tasks.lock().unwrap() = vec![task("stopped-old", Some("sha256:old"), true)];

        let built = fx
            .flow
            .for_runtime(RuntimeKind::Automation)
            .build(None)
            .await
            .expect("built");

        let PublishOutcome::Published { stale_tasks, .. } = built.publication.expect("published")
        else {
            panic!("not published");
        };
        assert_eq!(stale_tasks, Ok(Vec::new()));
        assert!(fx.server.record_of(RuntimeKind::Automation).is_some());
        assert_eq!(fx.server.record(), None);
        assert_eq!(fx.flow.state().await.unwrap(), TaskImageState::default());
    }

    #[tokio::test]
    async fn a_build_for_another_daemon_is_pushed_with_the_configured_prefix_and_published() {
        let fx = harness(
            Some(docker("daemon-a", USER)),
            Some("daemon-b"),
            Some("registry.example/team"),
        );

        let outcome = fx.flow.build(None).await.expect("built");

        let builds = fx.controller.builds();
        let expected = ImageFor {
            place: ImagePlace::Registry {
                prefix: Some("registry.example/team".into()),
            },
            user: USER,
        };
        assert_eq!(builds[0].image_for, expected);
        let PublishOutcome::Published { record, .. } = outcome.publication.expect("published")
        else {
            panic!("not published");
        };
        assert_eq!(fx.server.record().as_ref(), Some(&*record));
        let state = fx.flow.state().await.unwrap();
        assert_eq!(state.pending_publication, None);
        // The next check compares against what was just published.
        let baseline = fx.store().read_baseline().unwrap();
        assert_eq!(
            baseline.map(|record| record.generation),
            Some(record.generation)
        );
    }

    #[tokio::test]
    async fn a_registry_build_without_a_prefix_is_refused_before_anything_runs() {
        let fx = harness(Some(ImageCapability::Registry { user: USER }), None, None);

        let error = fx.flow.build(None).await.expect_err("no prefix");

        assert_eq!(error.kind, TaskImageErrorKind::Usage);
        assert!(error.message.contains("client.image.registry"), "{error}");
        assert!(fx.controller.builds().is_empty());
    }

    #[tokio::test]
    async fn a_failed_publication_keeps_the_build_and_a_later_publish_sends_it() {
        let fx = harness(Some(docker("daemon-a", USER)), Some("daemon-a"), None);
        *fx.server.publish_failure.lock().unwrap() =
            Some(ClientError::Unavailable("connection refused".into()));

        let outcome = fx.flow.build(None).await.expect("built");

        assert!(outcome.publication.is_err());
        assert!(fx.flow.state().await.unwrap().pending_publication.is_some());
        let later = fx
            .flow
            .publish_pending_at_start()
            .await
            .expect("a build waits");
        assert!(
            matches!(later, Ok(PublishOutcome::Published { .. })),
            "{later:?}"
        );
        assert_eq!(fx.flow.state().await.unwrap().pending_publication, None);
    }

    #[tokio::test]
    async fn a_build_based_on_an_older_record_is_dropped_and_a_new_check_is_due() {
        let fx = harness(Some(docker("daemon-a", USER)), Some("daemon-a"), None);
        *fx.server.publish_failure.lock().unwrap() =
            Some(ClientError::Unavailable("offline".into()));
        fx.flow.build(None).await.expect("built");
        // Meanwhile another computer publishes.
        fx.server.publish_directly(record(registry_image('e'), &[]));

        let outcome = fx.flow.publish_pending().await.expect("answered");

        assert_eq!(outcome, PublishOutcome::Stale);
        let state = fx.flow.state().await.unwrap();
        assert_eq!(state.pending_publication, None);
        assert_eq!(state.last_check, None);
        assert_eq!(
            fx.server.record().unwrap().record.image,
            registry_image('e')
        );
    }

    #[tokio::test]
    async fn a_build_that_the_server_finds_not_valid_is_dropped_with_its_reason() {
        let fx = harness(Some(docker("daemon-a", USER)), Some("daemon-a"), None);
        *fx.server.publish_failure.lock().unwrap() = Some(ClientError::Request {
            code: TASK_IMAGE_INVALID_CODE.into(),
            message: "tools are not supported".into(),
        });

        let outcome = fx.flow.build(None).await.expect("built");

        let error = outcome.publication.expect_err("refused");
        assert!(error.message.contains("tools are not supported"), "{error}");
        let state = fx.flow.state().await.unwrap();
        assert_eq!((state.pending_publication, state.last_check), (None, None));
        assert!(fx.flow.publish_pending_at_start().await.is_none());
    }

    #[tokio::test]
    async fn the_target_none_runs_no_check() {
        let fx = harness(Some(ImageCapability::None), None, None);
        fx.finds(vec![Finding::NotPublished]);

        let outcome = fx.flow.check(false).await.expect("answered");

        assert_eq!(outcome.report, None);
        assert!(!outcome.overview.needs_attention());
        assert!(fx.controller.checks().is_empty());
    }

    /// The access is compared besides the image: a secret or a host file
    /// that the image no longer brings stays in an open task until its
    /// refresh. The profile's own secrets do not count.
    #[test]
    fn refreshable_tasks_with_another_image_or_access_are_stale() {
        let secret = |name: &str| serde_json::json!({ "name": name, "env": "VARIABLE" });
        let home = |from: &str| serde_json::json!({ "from": from, "to": ".config/glab" });
        let mut published = record(registry_image('a'), &[("glab", "1.53.0")]);
        published.components[0].secrets =
            serde_json::from_value(serde_json::json!([secret("gitlab")])).unwrap();
        published.components[0].home =
            serde_json::from_value(serde_json::json!([home("~/.glab")])).unwrap();
        let published = PublishedTaskImage {
            generation: 2,
            published_at: chrono::Utc::now(),
            record: published,
        };
        let current = published.record.image.as_str().unwrap().to_string();
        let old = "registry.example/team/narsor-task-image@sha256:old";
        let glab = home("~/.glab");
        for (case, image, access, refreshable, stale) in [
            ("another image", Some(old), None, true, true),
            ("another image, running", Some(old), None, false, false),
            ("an older server", Some(&*current), None, true, false),
            ("no image", None, None, true, false),
            (
                "the same access",
                Some(&*current),
                Some(serde_json::json!({ "secrets": [secret("gitlab")], "home": [glab] })),
                true,
                false,
            ),
            (
                "secrets of the profile, one also of a component",
                Some(&*current),
                Some(serde_json::json!({
                    "other_secrets": [secret("gitlab"), secret("mine")], "home": [glab],
                })),
                true,
                false,
            ),
            (
                "a removed secret",
                Some(&*current),
                Some(serde_json::json!({
                    "secrets": [secret("gitlab"), secret("jira")], "home": [glab],
                })),
                true,
                true,
            ),
            (
                "a new secret",
                Some(&*current),
                Some(serde_json::json!({ "home": [glab] })),
                true,
                true,
            ),
            (
                "another host file",
                Some(&*current),
                Some(serde_json::json!({
                    "secrets": [secret("gitlab")], "home": [home("~/.other")],
                })),
                true,
                true,
            ),
        ] {
            let mut task = task("task", image, refreshable);
            task.task_image_access = access.map(|access| serde_json::from_value(access).unwrap());

            assert_eq!(
                !stale_tasks_of(vec![task], &published).is_empty(),
                stale,
                "{case}"
            );
        }
    }
}
