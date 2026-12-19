//! The task image check, build and publication flow that `narsor-cli`, the
//! TUI and `narsor-web` share (U8). Only this module publishes a record.
//!
//! ```text
//! status   GET record + target ─► effective target (KTD2)
//! check    status ─► baseline.json ─► narsor-controller local image check ─► state
//! build    status ─► target ─► baseline.json ─► narsor-controller local image build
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
    ImageCapability, ImageUser, PublishTaskImageRequest, PublishedTaskImage, TaskActionId,
    TaskImageReference, TaskImageStatus, TaskSummary, TASK_IMAGE_GENERATION_CONFLICT_CODE,
};
use narsor_shared::api_error::ClientError;
use narsor_shared::task_image_state::{TaskImageState, TaskImageStateError, TaskImageStateStore};
use serde::Deserialize;

use crate::api::launch::sibling_executable;
use crate::api::ApiClient;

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
        Self::failure(format!("task image state: {error}"))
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
    /// `GET /control/v1/task-image`: the published record and the target.
    fn task_image(&self) -> BoxFuture<'_, std::result::Result<TaskImageStatus, ClientError>>;

    /// `PUT /control/v1/task-image`.
    fn publish_task_image<'a>(
        &'a self,
        request: &'a PublishTaskImageRequest,
    ) -> BoxFuture<'a, std::result::Result<PublishedTaskImage, ClientError>>;

    /// The owner's tasks that are not archived.
    fn active_tasks(&self) -> BoxFuture<'_, std::result::Result<Vec<TaskSummary>, ClientError>>;
}

impl TaskImageServer for ApiClient {
    fn task_image(&self) -> BoxFuture<'_, std::result::Result<TaskImageStatus, ClientError>> {
        Box::pin(ApiClient::task_image(self))
    }

    fn publish_task_image<'a>(
        &'a self,
        request: &'a PublishTaskImageRequest,
    ) -> BoxFuture<'a, std::result::Result<PublishedTaskImage, ClientError>> {
        Box::pin(ApiClient::publish_task_image(self, request))
    }

    fn active_tasks(&self) -> BoxFuture<'_, std::result::Result<Vec<TaskSummary>, ClientError>> {
        Box::pin(async move {
            self.control_tasks_archived(false)
                .await
                .map(|list| list.tasks)
        })
    }
}

/// One `narsor-controller local image check`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckCommand {
    pub state_root: PathBuf,
    /// The published record to compare against.
    pub baseline: PathBuf,
    /// `None`: the controller's default `runtime.yaml`.
    pub runtime: Option<PathBuf>,
    /// "Check now": ignores the interval, runs and accepts changed catalog
    /// set scripts.
    pub manual: bool,
    /// Checks even when the last check is fresh, without the "Check now"
    /// acceptance of changed set scripts.
    pub force: bool,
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
        if let Some(runtime) = &self.runtime {
            args.extend(["--runtime".into(), runtime.clone().into()]);
        }
        if self.manual {
            args.push("--manual".into());
        } else if self.force {
            args.push("--force".into());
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
    pub runtime: Option<PathBuf>,
    /// The registry prefix to push to; `None` keeps the image local.
    pub push: Option<String>,
    /// The task user the image gets a passwd entry for.
    pub user: ImageUser,
}

impl BuildCommand {
    /// The controller's arguments.
    pub fn args(&self) -> Vec<OsString> {
        let mut args: Vec<OsString> = vec![
            "local".into(),
            "image".into(),
            "build".into(),
            "--state-root".into(),
            self.state_root.clone().into(),
            "--baseline".into(),
            self.baseline.clone().into(),
            "--user".into(),
            self.user.to_string().into(),
        ];
        if let Some(runtime) = &self.runtime {
            args.extend(["--runtime".into(), runtime.clone().into()]);
        }
        if let Some(prefix) = &self.push {
            args.extend(["--push".into(), prefix.into()]);
        }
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
/// Exit code 0 is done, 2 a usage error, anything else a failure; the
/// controller says why on stderr.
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
                     builds the task image"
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

/// This computer's Docker daemon: [`LocalDocker`] in the programs.
pub trait DockerDaemon: Send + Sync {
    /// The daemon id (`docker info`); `None` when Docker is not available.
    fn daemon_id(&self) -> BoxFuture<'_, Option<String>>;
}

/// How long `docker info` may take before Docker counts as not available.
const DOCKER_INFO_TIMEOUT: Duration = Duration::from_secs(10);

/// The `docker` CLI on this computer.
#[derive(Debug, Clone, Copy, Default)]
pub struct LocalDocker;

impl DockerDaemon for LocalDocker {
    fn daemon_id(&self) -> BoxFuture<'_, Option<String>> {
        Box::pin(async {
            // A hung daemon must not block the flow: give up after a while,
            // and `kill_on_drop` ends the `docker` process.
            let info = tokio::process::Command::new("docker")
                .args(["info", "--format", "{{.ID}}"])
                .stdin(Stdio::null())
                .stderr(Stdio::null())
                .kill_on_drop(true)
                .output();
            let output = tokio::time::timeout(DOCKER_INFO_TIMEOUT, info)
                .await
                .ok()?
                .ok()?;
            let id = String::from_utf8_lossy(&output.stdout).trim().to_string();
            (output.status.success() && !id.is_empty()).then_some(id)
        })
    }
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
    Local { user: ImageUser },
    /// The controller runs images from a registry: push and publish a
    /// digest reference.
    Registry { user: ImageUser },
}

impl PublicationTarget {
    /// The target of `capability` for a client whose Docker daemon is
    /// `local_daemon` (`None`: no Docker here).
    pub fn resolve(capability: Option<&ImageCapability>, local_daemon: Option<&str>) -> Self {
        match capability {
            None | Some(ImageCapability::Unrecognized) => Self::Unknown,
            Some(ImageCapability::None) => Self::None,
            Some(ImageCapability::Docker { daemon_id, user }) => {
                if local_daemon == Some(daemon_id.as_str()) {
                    Self::Local { user: *user }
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
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PublishOutcome {
    /// No build waits for publication.
    NothingWaiting,
    /// The server stored it.
    Published(Box<PublishedTaskImage>),
    /// Another record was published after the build's baseline (KTD10):
    /// the build was dropped and a new check is needed.
    Stale,
}

/// What [`TaskImageFlow::build`] did: the build, then its publication.
#[derive(Debug, Clone, PartialEq, Eq)]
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
    /// The `runtime.yaml` to use; `None`: the controller's default.
    pub runtime: Option<PathBuf>,
}

/// The image a record names, as a task summary writes it.
pub fn published_reference(record: &PublishedTaskImage) -> Option<&str> {
    match &record.record.image {
        TaskImageReference::Registry { reference } => Some(reference),
        TaskImageReference::Local { id, .. } => Some(id),
        TaskImageReference::Unrecognized => None,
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

/// The tasks of `tasks` that can refresh their environment now and run
/// another image than `record`. Tasks without an image are not listed.
pub fn stale_tasks_of(tasks: Vec<TaskSummary>, record: &PublishedTaskImage) -> Vec<TaskSummary> {
    let Some(published) = published_reference(record) else {
        return Vec::new();
    };
    tasks
        .into_iter()
        .filter(|task| {
            task.task_image
                .as_deref()
                .is_some_and(|image| image != published)
        })
        .filter(refresh_offered)
        .collect()
}

/// "Skip these versions": hides the visible findings until another value
/// shows up. Needs no server.
pub async fn skip(store: &TaskImageStateStore) -> Result<TaskImageState> {
    let store = store.clone();
    blocking(move || store.update(TaskImageState::skip_visible_findings)).await
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> std::result::Result<T, TaskImageStateError> + Send + 'static,
) -> Result<T> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|error| TaskImageError::failure(format!("task image state: {error}")))?
        .map_err(TaskImageError::state)
}

// ---------------------------------------------------------------------
// The flow
// ---------------------------------------------------------------------

/// The check, build and publication flow of one frontend.
#[derive(Clone)]
pub struct TaskImageFlow {
    server: Arc<dyn TaskImageServer>,
    controller: Arc<dyn ImageController>,
    docker: Arc<dyn DockerDaemon>,
    state_root: PathBuf,
    store: TaskImageStateStore,
    settings: TaskImageSettings,
}

impl TaskImageFlow {
    /// The flow for the state below `state_root` (`server.state`).
    pub fn new(
        server: Arc<dyn TaskImageServer>,
        controller: Arc<dyn ImageController>,
        docker: Arc<dyn DockerDaemon>,
        state_root: impl Into<PathBuf>,
        settings: TaskImageSettings,
    ) -> Self {
        let state_root = state_root.into();
        Self {
            store: TaskImageStateStore::new(&state_root),
            server,
            controller,
            docker,
            state_root,
            settings,
        }
    }

    /// The same flow with another `runtime.yaml`.
    pub fn with_runtime(mut self, runtime: PathBuf) -> Self {
        self.settings.runtime = Some(runtime);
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

    async fn server_status(&self) -> Result<TaskImageStatus> {
        self.server
            .task_image()
            .await
            .map_err(|error| TaskImageError::server("cannot read the published task image", error))
    }

    async fn target_of(&self, status: &TaskImageStatus) -> PublicationTarget {
        match &status.target {
            Some(ImageCapability::Docker { .. }) => {
                let local = self.docker.daemon_id().await;
                PublicationTarget::resolve(status.target.as_ref(), local.as_deref())
            }
            other => PublicationTarget::resolve(other.as_ref(), None),
        }
    }

    /// The published record, the effective target and the local state.
    pub async fn status(&self) -> Result<TaskImageOverview> {
        let status = self.server_status().await?;
        let target = self.target_of(&status).await;
        Ok(TaskImageOverview {
            record: status.record,
            target,
            state: self.state().await?,
        })
    }

    async fn write_baseline(&self, record: Option<&PublishedTaskImage>) -> Result<PathBuf> {
        let store = self.store.clone();
        let record = record.cloned();
        blocking(move || store.write_baseline(record.as_ref())).await?;
        Ok(self.store.paths().baseline_file())
    }

    /// Checks the task image against the published record. `manual` is
    /// "Check now": it ignores the interval and accepts changed catalog
    /// set scripts. A record published since the last check (another
    /// generation) also ignores the interval, so stale proposals go away.
    /// Nothing runs for the target `none`.
    pub async fn check(&self, manual: bool) -> Result<CheckOutcome> {
        let status = self.server_status().await?;
        let target = self.target_of(&status).await;
        if target == PublicationTarget::None {
            return Ok(CheckOutcome {
                overview: TaskImageOverview {
                    record: status.record,
                    target,
                    state: self.state().await?,
                },
                report: None,
            });
        }
        let published_generation = status.record.as_ref().map(|record| record.generation);
        let checked_generation = self
            .state()
            .await?
            .last_check
            .map(|check| check.baseline_generation);
        let record_changed =
            checked_generation.is_some_and(|generation| generation != published_generation);
        let baseline = self.write_baseline(status.record.as_ref()).await?;
        let report = self
            .controller
            .check(&CheckCommand {
                state_root: self.state_root.clone(),
                baseline,
                runtime: self.settings.runtime.clone(),
                manual,
                force: record_changed,
                interval: self.settings.check_interval,
            })
            .await?;
        Ok(CheckOutcome {
            overview: TaskImageOverview {
                record: status.record,
                target,
                state: self.state().await?,
            },
            report: Some(report),
        })
    }

    /// Builds the task image for the target and publishes it. `push` is an
    /// explicit registry prefix: it pushes even for a local target, and it
    /// wins over the recorded prefix and `client.image.registry`.
    pub async fn build(&self, push: Option<String>) -> Result<BuildOutcome> {
        let status = self.server_status().await?;
        let target = self.target_of(&status).await;
        let state = self.state().await?;
        let (push, user) =
            match target {
                PublicationTarget::None => return Err(TaskImageError::usage(
                    "The controller runs no task image (process mode); there is nothing to build.",
                )),
                PublicationTarget::Unknown => return Err(TaskImageError::failure(
                    "The controller of the instance has not said what image it runs; start it, \
                     wait for it to connect, and try again.",
                )),
                PublicationTarget::Local { user } => (push, user),
                PublicationTarget::Registry { user } => {
                    let prefix = push
                        .or(state.registry_prefix)
                        .or_else(|| self.settings.registry.clone())
                        .ok_or_else(|| {
                            TaskImageError::usage(
                                "The task image must be pushed to a registry that the controller \
                             of the instance can pull from. Set `client.image.registry` (for \
                             example `registry.example/team`), or give --push.",
                            )
                        })?;
                    (Some(prefix), user)
                }
            };
        let baseline = self.write_baseline(status.record.as_ref()).await?;
        let report = self
            .controller
            .build(&BuildCommand {
                state_root: self.state_root.clone(),
                baseline,
                runtime: self.settings.runtime.clone(),
                push,
                user,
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
    /// it ([`PublishOutcome::Stale`]); any other failure keeps it.
    pub async fn publish_pending(&self) -> Result<PublishOutcome> {
        let state = self.state().await?;
        let Some(pending) = state.pending_publication else {
            return Ok(PublishOutcome::NothingWaiting);
        };
        let request = PublishTaskImageRequest {
            expected_generation: pending.baseline_generation,
            record: pending.record.clone(),
        };
        match self.server.publish_task_image(&request).await {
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
                Ok(PublishOutcome::Published(Box::new(published)))
            }
            Err(ClientError::Refused { code, .. })
                if code == TASK_IMAGE_GENERATION_CONFLICT_CODE =>
            {
                let store = self.store.clone();
                blocking(move || {
                    store.update(|state| {
                        if state.pending_publication.as_ref() == Some(&pending) {
                            state.pending_publication = None;
                            // The next check runs at once.
                            state.last_check = None;
                        }
                    })
                })
                .await?;
                Ok(PublishOutcome::Stale)
            }
            Err(error) => Err(TaskImageError::server(
                "cannot publish the task image",
                error,
            )),
        }
    }

    /// For a frontend at its start: publishes a build that waits for
    /// publication (the user confirmed it, but the frontend ended before
    /// it was sent). `None` when nothing waits; the server is not asked.
    pub async fn publish_pending_at_start(&self) -> Option<Result<PublishOutcome>> {
        match self.state().await {
            Ok(state) if state.pending_publication.is_none() => None,
            Ok(_) => Some(self.publish_pending().await),
            Err(error) => Some(Err(error)),
        }
    }

    /// "Skip these versions".
    pub async fn skip(&self) -> Result<TaskImageState> {
        skip(&self.store).await
    }

    /// The owner's tasks that can refresh their environment now and run
    /// another image than `record` (R16).
    pub async fn stale_tasks(&self, record: &PublishedTaskImage) -> Result<Vec<TaskSummary>> {
        let tasks = self
            .server
            .active_tasks()
            .await
            .map_err(|error| TaskImageError::server("cannot list the tasks", error))?;
        Ok(stale_tasks_of(tasks, record))
    }
}

/// Doubles of the seams, for this crate's tests and the frontends' tests.
#[cfg(any(test, feature = "test-support"))]
pub mod testing {
    use std::collections::BTreeMap;
    use std::path::Path;
    use std::sync::Mutex;

    use chrono::Utc;
    use narsor_protocol::controller::{
        TaskImageBase, TaskImageComponentRecord, TaskImageRecord, TASK_IMAGE_RECORD_VERSION,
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

    /// The owner API in memory: one record with its generation, the
    /// target, the tasks; publication can be made to fail.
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
                }),
                tasks: Mutex::new(Vec::new()),
                publish_failure: Mutex::new(None),
                publications: Mutex::new(Vec::new()),
            }
        }

        /// Stores `record` as the next generation, as another computer
        /// would.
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

        fn active_tasks(
            &self,
        ) -> BoxFuture<'_, std::result::Result<Vec<TaskSummary>, ClientError>> {
            let tasks = self.tasks.lock().unwrap().clone();
            Box::pin(async move { Ok(tasks) })
        }
    }

    /// The one-shot controller as a double: `check` writes the configured
    /// findings, `build` a record of `image` waiting for publication, both
    /// into the real state file, the way the controller does.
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
                store: TaskImageStateStore::new(state_root),
                findings: Mutex::new(Vec::new()),
                image: Mutex::new(registry_image('a')),
                checks: Mutex::new(Vec::new()),
                builds: Mutex::new(Vec::new()),
            }
        }

        pub fn builds(&self) -> Vec<BuildCommand> {
            self.builds.lock().unwrap().clone()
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
                        });
                    })
                    .map_err(TaskImageError::state)?;
                Ok(BuildReport {
                    image: match image {
                        TaskImageReference::Registry { reference } => reference,
                        TaskImageReference::Local { id, .. } => id,
                        TaskImageReference::Unrecognized => String::new(),
                    },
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

    /// A task summary for the stale-task listing: `refreshable` is the
    /// server's offer of "Refresh environment".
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
}

#[cfg(test)]
mod tests {
    use narsor_shared::task_image_state::Finding;

    use super::testing::*;
    use super::*;

    struct Fixture {
        _dir: tempfile_dir::TempDir,
        server: Arc<FakeServer>,
        controller: Arc<FakeController>,
        flow: TaskImageFlow,
    }

    mod tempfile_dir {
        use std::path::PathBuf;

        pub struct TempDir(pub PathBuf);

        impl TempDir {
            pub fn new() -> Self {
                let path = std::env::temp_dir()
                    .join(format!("narsor-task-image-flow-{}", uuid::Uuid::new_v4()));
                std::fs::create_dir_all(&path).unwrap();
                Self(path)
            }
        }

        impl Drop for TempDir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
    }

    const USER: ImageUser = ImageUser {
        uid: 1001,
        gid: 1002,
    };

    fn fixture(
        target: Option<ImageCapability>,
        local_daemon: Option<&str>,
        registry: Option<&str>,
    ) -> Fixture {
        let dir = tempfile_dir::TempDir::new();
        let server = Arc::new(FakeServer::with_target(target));
        let controller = Arc::new(FakeController::new(&dir.0));
        let flow = TaskImageFlow::new(
            server.clone(),
            controller.clone(),
            Arc::new(FakeDocker(local_daemon.map(str::to_string))),
            &dir.0,
            TaskImageSettings {
                check_interval: Some(86_400),
                registry: registry.map(str::to_string),
                runtime: None,
            },
        );
        Fixture {
            _dir: dir,
            server,
            controller,
            flow,
        }
    }

    fn docker_target(daemon: &str) -> Option<ImageCapability> {
        Some(ImageCapability::Docker {
            daemon_id: daemon.into(),
            user: USER,
        })
    }

    #[test]
    fn the_target_follows_the_controller_and_this_computers_docker() {
        let docker = docker_target("daemon-a");
        let cases = [
            (None, Some("daemon-a"), PublicationTarget::Unknown),
            (Some(ImageCapability::None), None, PublicationTarget::None),
            (
                docker.clone(),
                Some("daemon-a"),
                PublicationTarget::Local { user: USER },
            ),
            // Another daemon (a network VM), or no Docker here: push.
            (
                docker.clone(),
                Some("daemon-b"),
                PublicationTarget::Registry { user: USER },
            ),
            (docker, None, PublicationTarget::Registry { user: USER }),
            (
                Some(ImageCapability::Registry { user: USER }),
                Some("daemon-a"),
                PublicationTarget::Registry { user: USER },
            ),
        ];
        for (capability, local, expected) in cases {
            assert_eq!(
                PublicationTarget::resolve(capability.as_ref(), local),
                expected,
                "{capability:?} with {local:?}"
            );
        }
    }

    #[tokio::test]
    async fn a_build_for_another_daemon_is_pushed_with_the_configured_prefix_and_published() {
        let fx = fixture(
            docker_target("daemon-a"),
            Some("daemon-b"),
            Some("registry.example/team"),
        );

        let outcome = fx.flow.build(None).await.expect("built");

        let builds = fx.controller.builds();
        assert_eq!(builds[0].push.as_deref(), Some("registry.example/team"));
        assert_eq!(builds[0].user, USER);
        let PublishOutcome::Published(published) = outcome.publication.expect("published") else {
            panic!("not published");
        };
        assert_eq!(fx.server.record().as_ref(), Some(&*published));
        let state = fx.flow.state().await.unwrap();
        assert_eq!(state.pending_publication, None);
        // The next check compares against what was just published.
        let baseline = fx.flow.store().read_baseline().unwrap();
        assert_eq!(
            baseline.map(|record| record.generation),
            Some(published.generation)
        );
    }

    #[tokio::test]
    async fn a_registry_build_without_a_prefix_is_refused_before_anything_runs() {
        let fx = fixture(Some(ImageCapability::Registry { user: USER }), None, None);

        let error = fx.flow.build(None).await.expect_err("no prefix");

        assert_eq!(error.kind, TaskImageErrorKind::Usage);
        assert!(error.message.contains("client.image.registry"), "{error}");
        assert!(fx.controller.builds().is_empty());
    }

    #[tokio::test]
    async fn a_failed_publication_keeps_the_build_and_a_later_publish_sends_it() {
        let fx = fixture(docker_target("daemon-a"), Some("daemon-a"), None);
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
            matches!(later, Ok(PublishOutcome::Published(_))),
            "{later:?}"
        );
        assert_eq!(fx.flow.state().await.unwrap().pending_publication, None);
    }

    #[tokio::test]
    async fn a_build_based_on_an_older_record_is_dropped_and_a_new_check_is_due() {
        let fx = fixture(docker_target("daemon-a"), Some("daemon-a"), None);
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
    async fn the_target_none_runs_no_check() {
        let fx = fixture(Some(ImageCapability::None), None, None);
        *fx.controller.findings.lock().unwrap() = vec![Finding::NotPublished];

        let outcome = fx.flow.check(false).await.expect("answered");

        assert_eq!(outcome.report, None);
        assert!(!outcome.overview.needs_attention());
        assert!(fx.controller.checks.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_record_published_since_a_fresh_check_forces_an_automatic_check() {
        let fx = fixture(docker_target("daemon-a"), Some("daemon-a"), None);
        fx.server.publish_directly(record(registry_image('a'), &[]));
        fx.flow.check(false).await.expect("first check");
        // Another computer publishes while the last check is still fresh.
        fx.server.publish_directly(record(registry_image('e'), &[]));

        fx.flow.check(false).await.expect("second check");

        let checks = fx.controller.checks.lock().unwrap().clone();
        assert!(!checks[0].force, "same generation: the interval decides");
        assert!(checks[1].force, "new generation: check now");
        assert!(!checks[1].manual);
        assert!(!checks[1].args().contains(&"--manual".into()));
    }

    #[test]
    fn only_refreshable_tasks_on_another_image_are_stale() {
        let published = PublishedTaskImage {
            generation: 2,
            published_at: chrono::Utc::now(),
            record: record(registry_image('a'), &[]),
        };
        let current = published_reference(&published).unwrap().to_string();
        let old = "registry.example/team/narsor-task-image@sha256:old";
        let tasks = vec![
            task("stopped-old", Some(old), true),
            task("running-old", Some(old), false),
            task("stopped-current", Some(&current), true),
            task("stopped-no-image", None, true),
        ];

        let stale = stale_tasks_of(tasks, &published);

        let ids: Vec<String> = stale.iter().map(|task| task.task_id.to_string()).collect();
        assert_eq!(ids, ["stopped-old"]);
    }
}
