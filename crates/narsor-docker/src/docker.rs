//! The Docker boundary of the local backend's container work mode (KTD2).
//!
//! The controller calls the `docker` CLI through [`DockerTransport`], not
//! through a Docker API crate — the way the repository calls `git`. The
//! production implementation, [`DockerCli`], runs `docker` with explicit
//! arguments and no shell; tests use the in-memory
//! [`FakeDocker`](crate::docker_fake::FakeDocker) instead.
//!
//! The trait is synchronous: a call can last as long as an image build, so
//! callers run it off the async thread (`spawn_blocking` or a job thread).
//!
//! Two engines run behind it ([`ContainerEngine`]): the `docker` CLI against a
//! rootful daemon, and the `podman` CLI, rootless or rootful. Rootless Docker
//! maps the host uid differently and breaks the ownership of task storage, so
//! [`DockerTransport::check_available`] refuses it. Rootless Podman keeps the
//! host uid in the container with `--userns=keep-id`.
//!
//! The container hardening of KTD5 is not a choice of the caller: a
//! [`RunRequest`] has no field for a privileged container or a host PID, IPC
//! or user namespace, and every container gets an init process, the host
//! network, no capabilities and `no-new-privileges`.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fmt;
use std::io;
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::mpsc;
use std::thread::JoinHandle;
use std::time::Duration;

use narsor_shared::cancel::CancelToken;
use narsor_shared::config::local_controller::{podman_daemon_id, ContainerEngine, MACHINE_ID_FILE};
use narsor_shared::config::ENV_PREFIX;
use narsor_shared::process_group::end_with_this_thread;
use serde_json::Value;

use crate::supervise::{supervise, Limits, Lines, Stopped, Stream};

/// The oldest Podman the work mode runs on: the first with every option and
/// output format this transport uses (`--userns=keep-id`, `--pull never`,
/// `events --format json`, `push --digestfile`).
pub const PODMAN_MIN_VERSION: (u64, u64) = (4, 4);

/// The program that reads a registry digest for Podman, which has no
/// `buildx imagetools`.
const SKOPEO: &str = "skopeo";

/// How long a short call (`info`, `inspect`, `ls`, `rm`, `logs`, `run`)
/// may take before it counts as an unreachable daemon.
pub const CALL_TIMEOUT: Duration = Duration::from_secs(30);

/// How long a `pull` or a `build` may take before it counts as an
/// unreachable daemon.
pub const BUILD_TIMEOUT: Duration = Duration::from_secs(15 * 60);

/// How long a cancelled call may take to end in order. The engine's program
/// uses it to stop the containers of a build that it runs itself (Podman).
const STOP_GRACE: Duration = Duration::from_secs(5);

/// How much of a failed command's output an error keeps (the end of it,
/// where a build log has its error).
const OUTPUT_TAIL_BYTES: usize = 4096;

/// The result of a transport call.
pub type DockerResult<T> = Result<T, DockerError>;

/// Why a transport call failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DockerError {
    /// The engine's program (named here) is not installed or not on `PATH`.
    NotInstalled(String),
    /// The daemon cannot be reached. A container is never reported missing
    /// because of this.
    Unreachable(String),
    /// The Docker daemon runs rootless, which the work mode does not support.
    Rootless,
    /// The engine is Docker, but the `docker` command is Podman's
    /// `podman-docker` shim.
    PodmanShim,
    /// The Podman found is older than [`PODMAN_MIN_VERSION`].
    TooOld { found: String, needed: String },
    /// The container or image does not exist.
    Missing(String),
    /// The caller cancelled the call, and its processes are gone.
    Cancelled,
    /// Any other failure: the command and what it said.
    Failed { command: String, message: String },
}

impl fmt::Display for DockerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotInstalled(program) => write!(
                f,
                "{program} not found: install it and put the `{program}` command on PATH, or \
                 set controller.local.engine to the engine this host has"
            ),
            Self::Unreachable(message) => {
                write!(f, "the container engine cannot be reached: {message}")
            }
            Self::Rootless => write!(
                f,
                "the Docker daemon runs rootless; the docker work mode needs rootful Docker or \
                 Podman (rootless Docker maps the host user differently). Use rootful Docker, \
                 or install Podman and set controller.local.engine: podman"
            ),
            Self::PodmanShim => write!(
                f,
                "the `docker` command is Podman (podman-docker); set controller.local.engine: \
                 podman"
            ),
            Self::TooOld { found, needed } => write!(
                f,
                "Podman {found} is too old for the docker work mode; it needs Podman {needed} \
                 or newer"
            ),
            Self::Missing(message) => write!(f, "{message}"),
            Self::Cancelled => write!(f, "the call was cancelled"),
            Self::Failed { command, message } => write!(f, "`{command}` failed: {message}"),
        }
    }
}

impl std::error::Error for DockerError {}

/// The state of a container, as the backend reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ContainerState {
    /// The container's process runs (Docker's `running`, also `paused`).
    Running,
    /// Created but not started yet (`created`, `restarting`).
    Starting,
    /// The process ended (`exited`, `dead`, `removing`; Podman's `stopped`,
    /// `stopping`) with this code.
    Exited(i32),
    /// No container has this name.
    Missing,
    /// The daemon cannot be reached, so the state is unknown.
    Unreachable(String),
}

/// What [`DockerTransport::inspect_image`] reports about an image.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageInfo {
    /// The content id, `sha256:…`.
    pub id: String,
    pub labels: BTreeMap<String, String>,
}

/// One container event of [`DockerTransport::follow_container_events`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContainerEvent {
    /// What happened (`start`, `die`, `destroy`, ...).
    pub action: String,
    /// The container's name.
    pub name: String,
    /// The container's labels, and what else Docker says of it.
    pub attributes: BTreeMap<String, String>,
}

/// The container events [`DockerCli`] follows: the ones that change what an
/// observation sees.
const FOLLOWED_EVENTS: [&str; 4] = ["start", "die", "destroy", "oom"];

/// The same events as Podman names them; [`parse_container_event`] reports
/// them with Docker's names.
const PODMAN_FOLLOWED_EVENTS: [&str; 4] = ["start", "died", "remove", "oom"];

/// One `docker build`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuildRequest {
    /// The build context directory.
    pub context: PathBuf,
    /// The Dockerfile; `None` uses `<context>/Dockerfile`.
    pub dockerfile: Option<PathBuf>,
    /// The tag the built image gets.
    pub tag: String,
    /// `--build-arg` values, in order.
    pub build_args: Vec<(String, String)>,
    pub labels: BTreeMap<String, String>,
}

/// A bind mount of a host path into the container.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mount {
    pub source: PathBuf,
    pub target: PathBuf,
    pub read_only: bool,
}

/// The host user the container runs as (KTD5).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UserIds {
    pub uid: u32,
    pub gid: u32,
}

impl From<narsor_protocol::controller::ImageUser> for UserIds {
    fn from(user: narsor_protocol::controller::ImageUser) -> Self {
        Self {
            uid: user.uid,
            gid: user.gid,
        }
    }
}

/// One container to create and start, in one `docker run -d` call.
///
/// The hardening of KTD5 is fixed by [`run_args`]; this request has no way
/// to ask for a privileged container, a host PID, IPC or user namespace or
/// extra capabilities.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunRequest {
    pub name: String,
    pub image: String,
    pub labels: BTreeMap<String, String>,
    pub user: UserIds,
    pub mounts: Vec<Mount>,
    /// Empty directories in memory, private to [`Self::user`].
    pub memory_dirs: Vec<PathBuf>,
    /// The complete environment of the container, as `KEY`/`VALUE` pairs.
    ///
    /// The values travel in the `docker` argv, which other local users can
    /// read in `ps`. That is acceptable because the environment is an
    /// allowlist of non-secret values (KTD7): secrets reach the container
    /// through a mounted secrets directory, never through this list.
    pub env: Vec<(String, String)>,
    pub workdir: Option<PathBuf>,
    /// The program the container runs; it replaces the image's entrypoint.
    pub program: String,
    pub args: Vec<String>,
}

/// The Docker operations the local backend needs.
pub trait DockerTransport: fmt::Debug + Send + Sync {
    /// Checks that a rootful daemon answers; returns its version.
    fn check_available(&self) -> DockerResult<String>;

    /// The id of the daemon (`docker info`): tells whether two programs
    /// use the same daemon, so a local image id is usable for both.
    fn daemon_id(&self) -> DockerResult<String>;

    /// The digest the tag `reference` points to in its registry, read
    /// without a pull, `sha256:<64 hex>`. For a multi-platform image it is
    /// the digest of the index, not of one platform's manifest.
    fn registry_digest(&self, reference: &str) -> DockerResult<String>;

    /// Pulls `reference` from its registry.
    fn pull_image(&self, reference: &str) -> DockerResult<()>;

    /// Builds and tags an image; returns what the tag now points at.
    fn build_image(&self, request: &BuildRequest) -> DockerResult<ImageInfo>;

    /// Pushes the tag `reference` to its registry with the user's own
    /// `docker login`; returns the pushed image by tag and digest,
    /// `<repository>:<tag>@sha256:<64 hex>`.
    fn push_image(&self, reference: &str) -> DockerResult<String>;

    /// The image `reference` (a tag or an id) points at; `None` when there
    /// is none.
    fn inspect_image(&self, reference: &str) -> DockerResult<Option<ImageInfo>>;

    /// The ids of the images that carry every one of `labels` (each `key`
    /// or `key=value`).
    fn list_images(&self, labels: &[String]) -> DockerResult<Vec<String>>;

    /// Removes an image; an image that is already gone is not an error.
    fn remove_image(&self, reference: &str) -> DockerResult<()>;

    /// Creates and starts a container; returns its id.
    fn run_container(&self, request: &RunRequest) -> DockerResult<String>;

    /// The state of the container `name`. A missing container and an
    /// unreachable daemon are states, not errors.
    fn inspect_container(&self, name: &str) -> DockerResult<ContainerState>;

    /// Stops and removes a container; a container that is already gone is
    /// not an error.
    fn remove_container(&self, name: &str) -> DockerResult<()>;

    /// The last `tail` lines the container's process wrote, its standard
    /// output and error together.
    fn container_logs(&self, name: &str, tail: usize) -> DockerResult<String>;

    /// Follows the daemon's events of the containers carrying `label`
    /// (`key=value`) and hands each to `on_event`, until the stream ends
    /// (`Ok`) or `on_event` returns false. Blocks for as long as the stream
    /// lasts, which is meant to be forever: run it on a thread of its own.
    ///
    /// `on_event` may also get `None` while no event comes, just to tell
    /// whether it still wants them.
    fn follow_container_events(
        &self,
        label: &str,
        on_event: &mut dyn FnMut(Option<ContainerEvent>) -> bool,
    ) -> DockerResult<()>;
}

/// The transport that runs the engine's CLI (`docker` or `podman`).
///
/// Every call has a deadline ([`CALL_TIMEOUT`], [`BUILD_TIMEOUT`] for a
/// pull or a build): a call that does not end in time is killed and reads as
/// an unreachable daemon, which callers treat as "try again later".
#[derive(Debug, Clone)]
pub struct DockerCli {
    engine: ContainerEngine,
    /// Whether this process runs as a user other than root: rootless
    /// Podman then keeps the host uid with `--userns=keep-id`.
    rootless: bool,
    program: PathBuf,
    call_timeout: Duration,
    build_timeout: Duration,
    /// Stops the call that runs, and every later one.
    cancel: CancelToken,
    /// Gets each line that a pull, a build or a push writes.
    output: Option<mpsc::Sender<String>>,
    /// Whether the calls belong to a client; see [`Self::for_client`].
    is_client: bool,
}

impl DockerCli {
    /// A transport that runs `engine`'s CLI.
    pub fn new(engine: ContainerEngine) -> Self {
        // SAFETY: `geteuid` has no preconditions and cannot fail.
        let euid = unsafe { libc::geteuid() };
        Self {
            engine,
            rootless: euid != 0,
            program: PathBuf::from(engine.as_str()),
            call_timeout: CALL_TIMEOUT,
            build_timeout: BUILD_TIMEOUT,
            cancel: CancelToken::default(),
            output: None,
            is_client: false,
        }
    }

    /// The transport of a program that a person started for a build: `cancel`
    /// stops its calls, `output` gets the lines of the long ones, and a call
    /// ends with the thread that waits for it. The engine's program, its
    /// plugins and its credential helpers get none of the `NARSOR_*`
    /// variables, which can hold the token of a server.
    pub fn for_client(
        engine: ContainerEngine,
        cancel: CancelToken,
        output: mpsc::Sender<String>,
    ) -> Self {
        Self {
            cancel,
            output: Some(output),
            is_client: true,
            ..Self::new(engine)
        }
    }

    /// The same transport with `program` in place of the engine's own.
    pub fn running(self, program: impl Into<PathBuf>) -> Self {
        Self {
            program: program.into(),
            ..self
        }
    }

    /// A Docker transport that runs `program` instead of `docker`, with
    /// these deadlines.
    #[cfg(test)]
    pub(crate) fn with_program(
        program: impl Into<PathBuf>,
        call_timeout: Duration,
        build_timeout: Duration,
    ) -> Self {
        Self {
            program: program.into(),
            call_timeout,
            build_timeout,
            ..Self::new(ContainerEngine::Docker)
        }
    }

    /// The engine this transport runs.
    pub fn engine(&self) -> ContainerEngine {
        self.engine
    }

    fn name(&self) -> &'static str {
        self.engine.as_str()
    }

    /// Runs a short call and returns its standard output.
    fn docker<S: AsRef<std::ffi::OsStr>>(&self, args: &[S]) -> DockerResult<String> {
        call_output(
            self.name(),
            self.run(self.name(), &self.program, args, self.call_timeout, None)?,
            args,
        )
    }

    /// Runs a pull, a build or a push and returns its standard output.
    fn docker_long<S: AsRef<std::ffi::OsStr>>(&self, args: &[S]) -> DockerResult<String> {
        call_output(
            self.name(),
            self.run(
                self.name(),
                &self.program,
                args,
                self.build_timeout,
                self.output.as_ref(),
            )?,
            args,
        )
    }

    /// Runs `program` with `args`, in a process group of its own, for at most
    /// `timeout`, and hands its lines to `output`. A call that does not end in
    /// time is killed with its group and reads as an unreachable daemon.
    fn run<S: AsRef<std::ffi::OsStr>>(
        &self,
        name: &str,
        program: &Path,
        args: &[S],
        timeout: Duration,
        output: Option<&mpsc::Sender<String>>,
    ) -> DockerResult<CallOutput> {
        if self.cancel.is_cancelled() {
            return Err(DockerError::Cancelled);
        }
        let mut command = Command::new(program);
        command
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .process_group(0);
        if self.is_client {
            end_with_this_thread(&mut command);
            for (name, _) in std::env::vars_os() {
                if name.as_encoded_bytes().starts_with(ENV_PREFIX.as_bytes()) {
                    command.env_remove(name);
                }
            }
        }
        let child = command
            .spawn()
            .map_err(|error| spawn_failure(name, &error, args))?;
        let limits = Limits {
            timeout,
            cancel: &self.cancel,
            stop_grace: STOP_GRACE,
            ends_leftovers: false,
        };
        let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
        let mut lines = [Lines::default(), Lines::default()];
        let mut on_line = |line| {
            if let Some(output) = output {
                // Nobody listens any more: the call goes on without.
                let _ = output.send(line);
            }
        };
        let ended = supervise(child, &limits, &mut |stream, bytes| {
            let (all, lines) = match stream {
                Stream::Out => (&mut stdout, &mut lines[0]),
                Stream::Err => (&mut stderr, &mut lines[1]),
            };
            all.extend_from_slice(bytes);
            lines.push(bytes, &mut on_line);
        });
        for rest in &mut lines {
            rest.end(&mut on_line);
        }
        match ended {
            Ok(status) => Ok(CallOutput {
                status,
                stdout,
                stderr,
            }),
            Err(Stopped::Cancelled) => Err(DockerError::Cancelled),
            Err(Stopped::TimedOut) => Err(DockerError::Unreachable(format!(
                "`{}` did not answer within {timeout:?}",
                command_line(name, args)
            ))),
            Err(Stopped::Wait(error)) => Err(DockerError::Failed {
                command: command_line(name, args),
                message: format!("cannot wait for {name}: {error}"),
            }),
        }
    }

    fn run_flags(&self) -> RunFlags {
        RunFlags::of(self.engine, self.rootless)
    }
}

impl DockerTransport for DockerCli {
    fn check_available(&self) -> DockerResult<String> {
        match self.engine {
            ContainerEngine::Docker => {
                if is_podman_shim(&self.docker(&["--version"])?) {
                    return Err(DockerError::PodmanShim);
                }
                let output = self.docker(&[
                    "info",
                    "--format",
                    r#"{"version":{{json .ServerVersion}},"security":{{json .SecurityOptions}}}"#,
                ])?;
                parse_info(&output)
            }
            ContainerEngine::Podman => {
                let output = self.docker(&[
                    "info",
                    "--format",
                    r#"{"version":{{json .Version.Version}}}"#,
                ])?;
                parse_podman_info(&output)
            }
        }
    }

    fn daemon_id(&self) -> DockerResult<String> {
        match self.engine {
            ContainerEngine::Docker => {
                let output = self.docker(&["info", "--format", "{{.ID}}"])?;
                let id = output.trim();
                if id.is_empty() {
                    return Err(unexpected("info", "no daemon id"));
                }
                Ok(id.to_string())
            }
            ContainerEngine::Podman => {
                let identity = self.docker(&[
                    "info",
                    "--format",
                    narsor_shared::config::local_controller::PODMAN_IDENTITY_FORMAT,
                ])?;
                let machine_id = std::fs::read_to_string(MACHINE_ID_FILE).map_err(|error| {
                    DockerError::Failed {
                        command: "podman info".into(),
                        message: format!("cannot read {MACHINE_ID_FILE}: {error}"),
                    }
                })?;
                podman_daemon_id(&machine_id, &identity)
                    .ok_or_else(|| unexpected("info", "no hostname or graph root"))
            }
        }
    }

    /// Docker: `docker buildx imagetools inspect` asks the registry for the
    /// descriptor the tag points to, with the user's own `docker login`,
    /// and pulls nothing. `.Manifest` is that root descriptor: the index of
    /// a multi-platform image, else the single manifest. (`docker manifest
    /// inspect` is not used: it shows the platform manifests of an index,
    /// not the index digest.)
    ///
    /// Podman has no `imagetools`: `skopeo inspect` reads the digest of the
    /// root manifest, with the user's own registry login, and pulls nothing.
    fn registry_digest(&self, reference: &str) -> DockerResult<String> {
        check_reference(reference)?;
        match self.engine {
            ContainerEngine::Docker => {
                let output = self.docker(&[
                    "buildx",
                    "imagetools",
                    "inspect",
                    "--format",
                    "{{json .Manifest}}",
                    reference,
                ])?;
                parse_manifest_digest(&output)
            }
            ContainerEngine::Podman => {
                let args = [
                    "inspect".to_string(),
                    "--format".to_string(),
                    "{{.Digest}}".to_string(),
                    format!("docker://{reference}"),
                ];
                let output =
                    match self.run(SKOPEO, Path::new(SKOPEO), &args, self.call_timeout, None) {
                        Ok(output) => call_output(SKOPEO, output, &args)?,
                        Err(DockerError::NotInstalled(_)) => {
                            return Err(DockerError::Failed {
                                command: "skopeo inspect".into(),
                                message: "skopeo is not installed; Podman reads registry digests \
                                      with skopeo"
                                    .into(),
                            })
                        }
                        Err(error) => return Err(error),
                    };
                parse_skopeo_digest(&output)
            }
        }
    }

    fn pull_image(&self, reference: &str) -> DockerResult<()> {
        check_reference(reference)?;
        self.docker_long(&["pull", "--quiet", reference]).map(drop)
    }

    fn build_image(&self, request: &BuildRequest) -> DockerResult<ImageInfo> {
        check_reference(&request.tag)?;
        self.docker_long(&build_args(request))?;
        self.inspect_image(&request.tag)?.ok_or_else(|| {
            DockerError::Missing(format!(
                "the image {} is gone right after its build",
                request.tag
            ))
        })
    }

    fn push_image(&self, reference: &str) -> DockerResult<String> {
        check_reference(reference)?;
        if self.engine == ContainerEngine::Podman {
            return self.podman_push(reference);
        }
        let pushed = self.docker_long(&["push", reference])?;
        let repo_digests = if push_output_digest(&pushed).is_some() {
            String::new()
        } else {
            self.docker(&[
                "image",
                "inspect",
                "--format",
                "{{json .RepoDigests}}",
                reference,
            ])?
        };
        pushed_digest(reference, &pushed, &repo_digests).ok_or_else(|| {
            unexpected(
                "image inspect",
                format!("no digest of the repository of {reference} after the push"),
            )
        })
    }

    fn inspect_image(&self, reference: &str) -> DockerResult<Option<ImageInfo>> {
        check_reference(reference)?;
        match self.docker(&["image", "inspect", reference]) {
            Ok(output) => parse_image_inspect(&output).map(Some),
            Err(DockerError::Missing(_)) => Ok(None),
            Err(error) => Err(error),
        }
    }

    fn list_images(&self, labels: &[String]) -> DockerResult<Vec<String>> {
        let output = self.docker(&list_images_args(labels))?;
        let mut ids: Vec<String> = lines(&output).iter().map(|id| image_id(id)).collect();
        // One line per tag: an image with two tags is listed twice.
        ids.sort();
        ids.dedup();
        Ok(ids)
    }

    fn remove_image(&self, reference: &str) -> DockerResult<()> {
        check_reference(reference)?;
        match self.docker(&["image", "rm", reference]) {
            Ok(_) | Err(DockerError::Missing(_)) => Ok(()),
            Err(error) => Err(error),
        }
    }

    fn run_container(&self, request: &RunRequest) -> DockerResult<String> {
        check_reference(&request.image)?;
        let output = self.docker(&run_args(request, self.run_flags()))?;
        Ok(output.trim().to_string())
    }

    fn inspect_container(&self, name: &str) -> DockerResult<ContainerState> {
        let output = self.docker(&inspect_container_args(name));
        container_state(output)
    }

    fn remove_container(&self, name: &str) -> DockerResult<()> {
        match self.docker(&remove_container_args(name)) {
            Ok(_) | Err(DockerError::Missing(_)) => Ok(()),
            Err(error) => Err(error),
        }
    }

    fn follow_container_events(
        &self,
        label: &str,
        on_event: &mut dyn FnMut(Option<ContainerEvent>) -> bool,
    ) -> DockerResult<()> {
        let args = container_events_args(self.engine, label);
        let mut child = Command::new(&self.program)
            .args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|error| spawn_failure(self.name(), &error, &args))?;
        let stderr = read_all(child.stderr.take().expect("stderr is piped"));
        let lines = read_lines(child.stdout.take().expect("stdout is piped"));
        let early = match pump_events(&lines, EVENTS_IDLE_TICK, on_event) {
            PumpEnd::Ended => None,
            PumpEnd::Unwanted => Some(Ok(())),
            PumpEnd::Failed(message) => Some(Err(DockerError::Failed {
                command: command_line(self.name(), &args),
                message: format!("cannot read the {} events: {message}", self.name()),
            })),
        };
        if let Some(outcome) = early {
            // Still running: nobody reads it any more.
            let _ = child.kill();
            let _ = child.wait();
            return outcome;
        }
        let status = child.wait().map_err(|error| DockerError::Failed {
            command: command_line(self.name(), &args),
            message: format!("cannot wait for {}: {error}", self.name()),
        })?;
        let stderr = stderr.join().unwrap_or_default();
        call_output(
            self.name(),
            CallOutput {
                status,
                stdout: Vec::new(),
                stderr,
            },
            &args,
        )
        .map(drop)
    }

    fn container_logs(&self, name: &str, tail: usize) -> DockerResult<String> {
        let args = container_logs_args(name, tail);
        // `logs` replays the container's standard error on its own standard
        // error, which is where a loader writes.
        let output = self.run(self.name(), &self.program, &args, self.call_timeout, None)?;
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        if output.status.success() {
            return Ok(tail_text(&format!("{stdout}{stderr}")));
        }
        Err(classify_failure(
            &command_line(self.name(), &args),
            &tail_text(&stderr),
        ))
    }
}

impl DockerCli {
    /// `podman push` prints no digest: it writes it to `--digestfile`.
    fn podman_push(&self, reference: &str) -> DockerResult<String> {
        let digest_file =
            std::env::temp_dir().join(format!("narsor-push-{}.digest", uuid::Uuid::new_v4()));
        let mut args: Vec<OsString> = vec!["push".into(), "--digestfile".into()];
        args.push(digest_file.clone().into_os_string());
        args.push(reference.into());
        let pushed = self.docker_long(&args);
        let digest = std::fs::read_to_string(&digest_file);
        let _ = std::fs::remove_file(&digest_file);
        pushed?;
        let digest = digest.map_err(|error| {
            unexpected("push", format!("no digest file after the push: {error}"))
        })?;
        let digest = digest.trim();
        if !is_sha256(digest) {
            return Err(unexpected(
                "push",
                format!("{digest:?} is no sha256 digest"),
            ));
        }
        Ok(format!("{reference}@{digest}"))
    }
}

/// What the engine adds to `run` beyond the fixed hardening of KTD5.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct RunFlags {
    /// Rootless Podman: map the host user to the same uid in the container,
    /// so files on task storage keep their owner.
    keep_id: bool,
    /// Podman: no SELinux label separation. Podman confines containers by
    /// default and SELinux then denies the bind mounts; Docker runs without
    /// label separation by default, so this matches Docker.
    no_selinux_label: bool,
}

impl RunFlags {
    pub(crate) fn of(engine: ContainerEngine, rootless: bool) -> Self {
        let podman = engine == ContainerEngine::Podman;
        Self {
            keep_id: podman && rootless,
            no_selinux_label: podman,
        }
    }
}

/// How long the event follower waits for a line before it asks its
/// callback (with `None`) whether events are still wanted: a quiet stream
/// still stops soon after its follower is no longer heard.
const EVENTS_IDLE_TICK: Duration = Duration::from_secs(1);

/// How [`pump_events`] ended.
#[derive(Debug, PartialEq, Eq)]
enum PumpEnd {
    /// The callback wanted no more events.
    Unwanted,
    /// The stream ended.
    Ended,
    /// Reading the stream failed.
    Failed(String),
}

/// The lines of `pipe`, read on a thread of their own until it ends, fails
/// or nobody receives them any more.
fn read_lines(pipe: impl io::Read + Send + 'static) -> mpsc::Receiver<io::Result<String>> {
    use std::io::BufRead as _;

    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        for line in io::BufReader::new(pipe).lines() {
            let failed = line.is_err();
            if sender.send(line).is_err() || failed {
                return;
            }
        }
    });
    receiver
}

/// Hands every container event of `lines` to `on_event`, and `None` after
/// each `idle` without one, until the callback returns false, the stream
/// ends or a read fails.
fn pump_events(
    lines: &mpsc::Receiver<io::Result<String>>,
    idle: Duration,
    on_event: &mut dyn FnMut(Option<ContainerEvent>) -> bool,
) -> PumpEnd {
    loop {
        let wanted = match lines.recv_timeout(idle) {
            Ok(Ok(line)) => match parse_container_event(&line) {
                Some(event) => on_event(Some(event)),
                None => {
                    tracing::debug!(%line, "docker events: an event that cannot be read");
                    continue;
                }
            },
            Ok(Err(error)) => return PumpEnd::Failed(error.to_string()),
            Err(mpsc::RecvTimeoutError::Timeout) => on_event(None),
            Err(mpsc::RecvTimeoutError::Disconnected) => return PumpEnd::Ended,
        };
        if !wanted {
            return PumpEnd::Unwanted;
        }
    }
}

pub(crate) fn container_events_args(engine: ContainerEngine, label: &str) -> Vec<OsString> {
    let (format, events) = match engine {
        ContainerEngine::Docker => ("{{json .}}", FOLLOWED_EVENTS),
        ContainerEngine::Podman => ("json", PODMAN_FOLLOWED_EVENTS),
    };
    let mut args: Vec<OsString> = vec![
        "events".into(),
        "--format".into(),
        format.into(),
        "--filter".into(),
        "type=container".into(),
        "--filter".into(),
        format!("label={label}").into(),
    ];
    for event in events {
        args.push("--filter".into());
        args.push(format!("event={event}").into());
    }
    args
}

/// One line of `docker events --format '{{json .}}'` or of `podman events
/// --format json`; `None` when it is no container event. Podman's event
/// names are reported as Docker's (`died` as `die`, `remove` as `destroy`).
pub(crate) fn parse_container_event(line: &str) -> Option<ContainerEvent> {
    let event: Value = serde_json::from_str(line).ok()?;
    if event["Type"] != "container" {
        return None;
    }
    if event.get("Actor").is_none() {
        return parse_podman_event(&event);
    }
    let actor = &event["Actor"];
    let attributes: BTreeMap<String, String> = actor["Attributes"]
        .as_object()
        .map(|attributes| {
            attributes
                .iter()
                .filter_map(|(key, value)| Some((key.clone(), value.as_str()?.to_string())))
                .collect()
        })
        .unwrap_or_default();
    Some(ContainerEvent {
        action: event["Action"].as_str()?.to_string(),
        name: attributes.get("name").cloned().unwrap_or_default(),
        attributes,
    })
}

/// A Podman event: `Status`, `Name` and `Attributes` at the top level.
fn parse_podman_event(event: &Value) -> Option<ContainerEvent> {
    let action = match event["Status"].as_str()? {
        "died" => "die",
        "remove" => "destroy",
        other => other,
    };
    let attributes = event["Attributes"]
        .as_object()
        .map(|attributes| {
            attributes
                .iter()
                .filter_map(|(key, value)| Some((key.clone(), value.as_str()?.to_string())))
                .collect()
        })
        .unwrap_or_default();
    Some(ContainerEvent {
        action: action.to_string(),
        name: event["Name"].as_str().unwrap_or_default().to_string(),
        attributes,
    })
}

fn list_images_args(labels: &[String]) -> Vec<OsString> {
    let mut args: Vec<OsString> = ["image", "ls", "--quiet", "--no-trunc"]
        .into_iter()
        .map(OsString::from)
        .collect();
    for label in labels {
        // Docker requires every `label` filter to match.
        args.push("--filter".into());
        args.push(format!("label={label}").into());
    }
    args
}

pub(crate) fn container_logs_args(name: &str, tail: usize) -> Vec<OsString> {
    vec![
        "logs".into(),
        "--tail".into(),
        tail.to_string().into(),
        name.into(),
    ]
}

/// The arguments that create and start the container of `request` with the
/// hardening of KTD5, plus what the engine adds (`flags`).
pub(crate) fn run_args(request: &RunRequest, flags: RunFlags) -> Vec<OsString> {
    let mut args: Vec<OsString> = ["run", "--detach", "--pull", "never", "--name"]
        .into_iter()
        .map(OsString::from)
        .collect();
    args.push(request.name.clone().into());
    for (key, value) in &request.labels {
        args.push("--label".into());
        args.push(format!("{key}={value}").into());
    }
    args.push("--user".into());
    args.push(format!("{}:{}", request.user.uid, request.user.gid).into());
    for fixed in [
        "--init",
        "--network",
        "host",
        "--cap-drop",
        "ALL",
        "--security-opt",
        "no-new-privileges",
    ] {
        args.push(fixed.into());
    }
    if flags.no_selinux_label {
        args.push("--security-opt".into());
        args.push("label=disable".into());
    }
    if flags.keep_id {
        args.push("--userns=keep-id".into());
    }
    for mount in &request.mounts {
        args.push("--mount".into());
        args.push(mount_spec(mount));
    }
    for dir in &request.memory_dirs {
        let mut spec = dir.clone().into_os_string();
        spec.push(format!(
            ":rw,exec,nosuid,nodev,mode=0700,uid={},gid={}",
            request.user.uid, request.user.gid
        ));
        args.push("--tmpfs".into());
        args.push(spec);
    }
    for (key, value) in &request.env {
        args.push("--env".into());
        args.push(format!("{key}={value}").into());
    }
    if let Some(workdir) = &request.workdir {
        args.push("--workdir".into());
        args.push(workdir.into());
    }
    args.push("--entrypoint".into());
    args.push(request.program.clone().into());
    args.push(request.image.clone().into());
    args.extend(request.args.iter().map(OsString::from));
    args
}

pub(crate) fn inspect_container_args(name: &str) -> Vec<OsString> {
    ["container", "inspect", name]
        .into_iter()
        .map(OsString::from)
        .collect()
}

pub(crate) fn remove_container_args(name: &str) -> Vec<OsString> {
    ["container", "rm", "--force", "--volumes", name]
        .into_iter()
        .map(OsString::from)
        .collect()
}

fn build_args(request: &BuildRequest) -> Vec<OsString> {
    // `--force-rm`: the legacy builder keeps the container of a failed
    // step otherwise; BuildKit accepts the flag and has no such container.
    let mut args: Vec<OsString> = vec![
        "build".into(),
        "--force-rm".into(),
        "--tag".into(),
        request.tag.clone().into(),
    ];
    if let Some(dockerfile) = &request.dockerfile {
        args.push("--file".into());
        args.push(dockerfile.into());
    }
    for (key, value) in &request.build_args {
        args.push("--build-arg".into());
        args.push(format!("{key}={value}").into());
    }
    for (key, value) in &request.labels {
        args.push("--label".into());
        args.push(format!("{key}={value}").into());
    }
    args.push(request.context.clone().into());
    args
}

/// A `--mount` value. Docker reads it as one CSV record, so a field with a
/// comma or a quote is quoted.
fn mount_spec(mount: &Mount) -> OsString {
    let mut fields = vec![
        "type=bind".to_string(),
        csv_field(&format!("source={}", mount.source.display())),
        csv_field(&format!("target={}", mount.target.display())),
    ];
    if mount.read_only {
        fields.push("readonly".to_string());
    }
    fields.join(",").into()
}

fn csv_field(field: &str) -> String {
    if field.contains([',', '"']) {
        format!("\"{}\"", field.replace('"', "\"\""))
    } else {
        field.to_string()
    }
}

/// The pushed image of `tag` by tag and digest,
/// `<repository>:<tag>@sha256:<64 hex>`, written as `tag` writes it: the digest `docker push` printed
/// (`… digest: sha256:<hex> size: …`), else the one entry of
/// `repo_digests_json` (the `RepoDigests` of `docker image inspect`) of the
/// tag's repository, Docker Hub names normalised. Two entries of the
/// repository (an older push among them) give no answer rather than a guess.
pub(crate) fn pushed_digest(
    tag: &str,
    push_output: &str,
    repo_digests_json: &str,
) -> Option<String> {
    let repository = repository_of(tag);
    if let Some(digest) = push_output_digest(push_output) {
        return Some(format!("{tag}@{digest}"));
    }
    let wanted = normalised_repository(repository);
    let digests: Vec<String> = serde_json::from_str(repo_digests_json.trim())
        .ok()
        .flatten()
        .unwrap_or_default();
    let mut matching = digests.iter().filter_map(|entry| {
        let (name, digest) = entry.split_once('@')?;
        (normalised_repository(name) == wanted && is_sha256(digest)).then_some(digest)
    });
    match (matching.next(), matching.next()) {
        (Some(digest), None) => Some(format!("{tag}@{digest}")),
        _ => None,
    }
}

/// The last `digest: sha256:<64 hex>` of a `docker push` output.
fn push_output_digest(output: &str) -> Option<&str> {
    output.lines().rev().find_map(|line| {
        let start = line.find("digest: ")? + "digest: ".len();
        let digest = line[start..].split_whitespace().next()?;
        is_sha256(digest).then_some(digest)
    })
}

fn is_sha256(digest: &str) -> bool {
    digest.strip_prefix("sha256:").is_some_and(|hex| {
        hex.len() == 64
            && hex
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}

/// `repository` as Docker shows a Docker Hub name: without `docker.io/`,
/// `index.docker.io/` or `library/`.
fn normalised_repository(repository: &str) -> &str {
    let name = repository
        .strip_prefix("docker.io/")
        .or_else(|| repository.strip_prefix("index.docker.io/"))
        .unwrap_or(repository);
    name.strip_prefix("library/").unwrap_or(name)
}

/// The repository of `tag` (`<repository>:<tag>`): a colon before the
/// last `/` is a registry port, not a tag.
pub(crate) fn repository_of(tag: &str) -> &str {
    let last_slash = tag.rfind('/').map_or(0, |index| index + 1);
    match tag[last_slash..].rfind(':') {
        Some(colon) => &tag[..last_slash + colon],
        None => tag,
    }
}

/// A reference that starts with `-` would be read as an option.
fn check_reference(reference: &str) -> DockerResult<()> {
    if reference.is_empty() || reference.starts_with('-') {
        return Err(DockerError::Failed {
            command: "image reference".to_string(),
            message: format!("{reference:?} is not an image reference"),
        });
    }
    Ok(())
}

/// What a finished call printed and how it ended.
struct CallOutput {
    status: ExitStatus,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

fn read_all(mut pipe: impl io::Read + Send + 'static) -> JoinHandle<Vec<u8>> {
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = pipe.read_to_end(&mut bytes);
        bytes
    })
}

/// The standard output of a call of `name` that succeeded, else its error.
fn call_output<S: AsRef<std::ffi::OsStr>>(
    name: &str,
    output: CallOutput,
    args: &[S],
) -> DockerResult<String> {
    if output.status.success() {
        return Ok(String::from_utf8_lossy(&output.stdout).into_owned());
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    let message = if stderr.trim().is_empty() {
        tail_text(&String::from_utf8_lossy(&output.stdout))
    } else {
        tail_text(&stderr)
    };
    Err(classify_failure(&command_line(name, args), &message))
}

fn spawn_failure<S: AsRef<std::ffi::OsStr>>(
    name: &str,
    error: &io::Error,
    args: &[S],
) -> DockerError {
    if error.kind() == io::ErrorKind::NotFound {
        DockerError::NotInstalled(name.to_string())
    } else {
        DockerError::Failed {
            command: command_line(name, args),
            message: format!("cannot start {name}: {error}"),
        }
    }
}

fn command_line<S: AsRef<std::ffi::OsStr>>(name: &str, args: &[S]) -> String {
    // The words before the first option name the operation; the values
    // after them need not repeat in every log line.
    let words: Vec<_> = args
        .iter()
        .map(|arg| arg.as_ref().to_string_lossy().into_owned())
        .take_while(|word| !word.starts_with('-'))
        .collect();
    if words.is_empty() {
        // A call that is only an option, such as `--version`.
        let first = args
            .first()
            .map(|arg| arg.as_ref().to_string_lossy().into_owned());
        return format!("{name} {}", first.unwrap_or_default());
    }
    format!("{name} {}", words.join(" "))
}

/// Maps what a failed `docker` or `podman` command said to an error.
pub(crate) fn classify_failure(command: &str, stderr: &str) -> DockerError {
    let lower = stderr.to_lowercase();
    let message = stderr.trim().to_string();
    const UNREACHABLE: [&str; 6] = [
        "cannot connect to the docker daemon",
        "is the docker daemon running",
        "failed to connect to the docker api",
        "permission denied while trying to connect to the docker",
        "cannot connect to podman",
        "unable to connect to podman",
    ];
    const MISSING: [&str; 4] = [
        "no such container",
        "no such object",
        "no such image",
        "image not known",
    ];
    if UNREACHABLE.iter().any(|marker| lower.contains(marker)) {
        DockerError::Unreachable(message)
    } else if MISSING.iter().any(|marker| lower.contains(marker)) {
        DockerError::Missing(message)
    } else {
        DockerError::Failed {
            command: command.to_string(),
            message,
        }
    }
}

/// Reads the `docker info` template output of [`DockerCli::check_available`].
pub(crate) fn parse_info(output: &str) -> DockerResult<String> {
    let info: Value =
        serde_json::from_str(output.trim()).map_err(|error| unexpected("info", error))?;
    let rootless = info["security"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .any(|option| option.contains("rootless"));
    if rootless {
        return Err(DockerError::Rootless);
    }
    info["version"]
        .as_str()
        .filter(|version| !version.is_empty())
        .map(str::to_string)
        .ok_or_else(|| unexpected("info", "no server version"))
}

/// Whether `docker --version` printed Podman's version: the `docker`
/// command is the `podman-docker` shim.
pub(crate) fn is_podman_shim(version_output: &str) -> bool {
    version_output
        .trim_start()
        .to_lowercase()
        .starts_with("podman")
}

/// Reads the `podman info` template output of
/// [`DockerCli::check_available`]: the version, refused below
/// [`PODMAN_MIN_VERSION`].
pub(crate) fn parse_podman_info(output: &str) -> DockerResult<String> {
    let info: Value =
        serde_json::from_str(output.trim()).map_err(|error| unexpected("info", error))?;
    let version = info["version"]
        .as_str()
        .filter(|version| !version.is_empty())
        .ok_or_else(|| unexpected("info", "no Podman version"))?;
    let mut numbers = version
        .split(['.', '-', '+'])
        .map(|part| part.parse::<u64>().ok());
    let found = (
        numbers.next().flatten().unwrap_or(0),
        numbers.next().flatten().unwrap_or(0),
    );
    if found < PODMAN_MIN_VERSION {
        let (major, minor) = PODMAN_MIN_VERSION;
        return Err(DockerError::TooOld {
            found: version.to_string(),
            needed: format!("{major}.{minor}"),
        });
    }
    Ok(version.to_string())
}

/// Reads the digest `skopeo inspect --format '{{.Digest}}'` prints.
pub(crate) fn parse_skopeo_digest(output: &str) -> DockerResult<String> {
    let digest = output.trim();
    if is_sha256(digest) {
        Ok(digest.to_string())
    } else {
        Err(DockerError::Failed {
            command: "skopeo inspect".into(),
            message: format!("unexpected output: {digest:?} is no sha256 digest"),
        })
    }
}

/// An image id as Docker writes it, `sha256:<hex>`; Podman leaves the
/// prefix out.
fn image_id(id: &str) -> String {
    if id.starts_with("sha256:") {
        id.to_string()
    } else {
        format!("sha256:{id}")
    }
}

/// Reads the root descriptor `{"mediaType":…,"digest":…,"size":…}` that
/// [`DockerCli::registry_digest`] prints.
pub(crate) fn parse_manifest_digest(output: &str) -> DockerResult<String> {
    let descriptor: Value = serde_json::from_str(output.trim())
        .map_err(|error| unexpected("buildx imagetools inspect", error))?;
    descriptor["digest"]
        .as_str()
        .filter(|digest| is_sha256(digest))
        .map(str::to_string)
        .ok_or_else(|| unexpected("buildx imagetools inspect", "no sha256 digest"))
}

fn parse_image_inspect(output: &str) -> DockerResult<ImageInfo> {
    let image = first_object(output, "image inspect")?;
    let id = image_id(
        image["Id"]
            .as_str()
            .ok_or_else(|| unexpected("image inspect", "no Id"))?,
    );
    let labels = image["Config"]["Labels"]
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(key, value)| Some((key.clone(), value.as_str()?.to_string())))
        .collect();
    Ok(ImageInfo { id, labels })
}

/// The container state from the outcome of `docker container inspect`.
pub(crate) fn container_state(output: DockerResult<String>) -> DockerResult<ContainerState> {
    let output = match output {
        Ok(output) => output,
        Err(DockerError::Missing(_)) => return Ok(ContainerState::Missing),
        Err(DockerError::Unreachable(message)) => return Ok(ContainerState::Unreachable(message)),
        Err(error) => return Err(error),
    };
    let container = first_object(&output, "container inspect")?;
    let state = &container["State"];
    let code = || {
        state["ExitCode"]
            .as_i64()
            .and_then(|code| i32::try_from(code).ok())
            .unwrap_or(-1)
    };
    match state["Status"].as_str() {
        Some("running" | "paused") => Ok(ContainerState::Running),
        // Podman: `configured` and `initialized` come before `running`.
        Some("created" | "restarting" | "configured" | "initialized") => {
            Ok(ContainerState::Starting)
        }
        Some("exited" | "dead" | "removing" | "stopped" | "stopping") => {
            Ok(ContainerState::Exited(code()))
        }
        other => Err(unexpected(
            "container inspect",
            format!("unknown status {other:?}"),
        )),
    }
}

/// The first element of the JSON array `docker … inspect` prints.
fn first_object(output: &str, what: &str) -> DockerResult<Value> {
    let parsed: Value =
        serde_json::from_str(output.trim()).map_err(|error| unexpected(what, error))?;
    match parsed {
        Value::Array(mut items) if !items.is_empty() => Ok(items.swap_remove(0)),
        _ => Err(unexpected(what, "an empty answer")),
    }
}

fn unexpected(what: &str, detail: impl fmt::Display) -> DockerError {
    DockerError::Failed {
        command: what.to_string(),
        message: format!("unexpected output: {detail}"),
    }
}

fn lines(output: &str) -> Vec<String> {
    output
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_string)
        .collect()
}

fn tail_text(text: &str) -> String {
    let text = text.trim();
    if text.len() <= OUTPUT_TAIL_BYTES {
        return text.to_string();
    }
    let mut start = text.len() - OUTPUT_TAIL_BYTES;
    while !text.is_char_boundary(start) {
        start += 1;
    }
    format!("…{}", &text[start..])
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;

    #[test]
    fn the_pushed_reference_keeps_the_tag_and_the_digest_of_this_push() {
        let a = format!("sha256:{}", "a".repeat(64));
        let b = format!("sha256:{}", "b".repeat(64));
        let pushed_a = format!("t: digest: {a} size: 1573\n");
        let image = "registry.example/team/narsor-runner-image";
        let hub = "docker.io/team/narsor-runner-image";
        // (tag, `docker push` output, RepoDigests, expected)
        let cases = [
            // The push names its digest: an older RepoDigest does not matter.
            (
                format!("{image}:t"),
                format!("The push refers to repository [{image}]\n{pushed_a}"),
                format!(r#"["{image}@{b}"]"#),
                Some(format!("{image}:t@{a}")),
            ),
            // Docker Hub: inspect shortens the name; the push output decides.
            (
                format!("{hub}:t"),
                pushed_a.clone(),
                format!(r#"["team/narsor-runner-image@{b}"]"#),
                Some(format!("{hub}:t@{a}")),
            ),
            // No digest in the output: the one RepoDigest of the repository,
            // Docker Hub names normalised.
            (
                format!("{hub}:t"),
                String::new(),
                format!(r#"["team/narsor-runner-image@{a}"]"#),
                Some(format!("{hub}:t@{a}")),
            ),
            (
                "docker.io/library/narsor-runner-image:t".to_string(),
                String::new(),
                format!(r#"["narsor-runner-image@{a}"]"#),
                Some(format!("docker.io/library/narsor-runner-image:t@{a}")),
            ),
            (
                format!("{image}:t"),
                String::new(),
                format!(r#"["other.example/x/narsor-runner-image@{b}","{image}@{a}"]"#),
                Some(format!("{image}:t@{a}")),
            ),
            // Two digests of the repository, one of them stale: no guess.
            (
                format!("{image}:t"),
                String::new(),
                format!(r#"["{image}@{b}","{image}@{a}"]"#),
                None,
            ),
            (format!("{image}:t"), String::new(), "[]".to_string(), None),
            (
                format!("{image}:t"),
                String::new(),
                "null".to_string(),
                None,
            ),
            (
                "localhost:5000/x/narsor-runner-image:t".to_string(),
                String::new(),
                format!(r#"["localhost:5000/x/narsor-runner-image@{a}"]"#),
                Some(format!("localhost:5000/x/narsor-runner-image:t@{a}")),
            ),
            (
                "localhost:5000/x/narsor-runner-image:t".to_string(),
                String::new(),
                format!(r#"["localhost/x/narsor-runner-image@{b}"]"#),
                None,
            ),
        ];
        for (tag, output, json, expected) in cases {
            assert_eq!(
                pushed_digest(&tag, &output, &json),
                expected,
                "{tag} {output:?} {json}"
            );
        }
    }

    fn strings(args: Vec<OsString>) -> Vec<String> {
        args.into_iter()
            .map(|arg| arg.into_string().unwrap())
            .collect()
    }

    #[test]
    fn run_builds_a_hardened_container_from_the_request() {
        let request = task_request();

        let args = strings(run_args(
            &request,
            RunFlags::of(ContainerEngine::Docker, true),
        ));

        assert_eq!(
            args,
            [
                "run",
                "--detach",
                "--pull",
                "never",
                "--name",
                "narsor-task-1",
                "--label",
                "narsor.task=t1",
                "--user",
                "1000:100",
                "--init",
                "--network",
                "host",
                "--cap-drop",
                "ALL",
                "--security-opt",
                "no-new-privileges",
                "--mount",
                "type=bind,source=/srv/tasks/t1,target=/srv/tasks/t1",
                "--mount",
                "type=bind,\"source=/home/u/odd,dir\",\"target=/opt/odd,dir\",readonly",
                "--tmpfs",
                "/run/home:rw,exec,nosuid,nodev,mode=0700,uid=1000,gid=100",
                "--env",
                "TERM=xterm",
                "--workdir",
                "/srv/tasks/t1",
                "--entrypoint",
                "/opt/narsor/narsor-runner",
                "narsor/task:abc",
                "--task",
                "t1",
            ]
        );
        for forbidden in ["--privileged", "--pid", "--ipc", "--userns", "--cap-add"] {
            assert!(!args.iter().any(|arg| arg.starts_with(forbidden)));
        }
    }

    /// Podman keeps every option Docker gets and adds only what keeps task
    /// storage usable: the host uid (rootless) and no SELinux label.
    #[test]
    fn podman_runs_keep_the_docker_hardening_and_the_host_user() {
        let request = task_request();
        let docker = strings(run_args(
            &request,
            RunFlags::of(ContainerEngine::Docker, true),
        ));
        // (engine run as non-root, keep-id expected)
        for (rootless, keep_id) in [(true, true), (false, false)] {
            let podman = strings(run_args(
                &request,
                RunFlags::of(ContainerEngine::Podman, rootless),
            ));

            let added: Vec<&String> = podman.iter().filter(|arg| !docker.contains(arg)).collect();
            let mut expected = vec!["label=disable"];
            if keep_id {
                expected.push("--userns=keep-id");
            }
            assert_eq!(added, expected, "rootless {rootless}");
            assert!(
                docker.iter().all(|arg| podman.contains(arg)),
                "rootless {rootless}"
            );
            let user = podman.iter().position(|arg| arg == "--user").unwrap();
            assert_eq!(podman[user + 1], "1000:100");
            for forbidden in ["--privileged", "--pid", "--ipc", "--cap-add"] {
                assert!(!podman.iter().any(|arg| arg.starts_with(forbidden)));
            }
        }
    }

    fn task_request() -> RunRequest {
        RunRequest {
            name: "narsor-task-1".into(),
            image: "narsor/task:abc".into(),
            labels: BTreeMap::from([("narsor.task".into(), "t1".into())]),
            user: UserIds {
                uid: 1000,
                gid: 100,
            },
            mounts: vec![
                Mount {
                    source: "/srv/tasks/t1".into(),
                    target: "/srv/tasks/t1".into(),
                    read_only: false,
                },
                Mount {
                    source: "/home/u/odd,dir".into(),
                    target: "/opt/odd,dir".into(),
                    read_only: true,
                },
            ],
            memory_dirs: vec!["/run/home".into()],
            env: vec![("TERM".into(), "xterm".into())],
            workdir: Some("/srv/tasks/t1".into()),
            program: "/opt/narsor/narsor-runner".into(),
            args: vec!["--task".into(), "t1".into()],
        }
    }

    #[test]
    fn a_docker_events_line_reads_as_the_containers_event() {
        let args = strings(container_events_args(
            ContainerEngine::Docker,
            "io.narsor.managed=true",
        ));
        assert!(args.starts_with(&["events".into(), "--format".into(), "{{json .}}".into()]));
        assert!(args.contains(&"label=io.narsor.managed=true".to_string()));
        assert!(args.contains(&"event=die".to_string()));

        let line = r#"{"status":"die","id":"abc","from":"narsor-task:1","Type":"container","Action":"die","Actor":{"ID":"abc","Attributes":{"exitCode":"137","io.narsor.managed":"true","name":"narsor-local-1"}},"scope":"local","time":1}"#;
        let event = parse_container_event(line).expect("a container event");
        assert_eq!(event.action, "die");
        assert_eq!(event.name, "narsor-local-1");
        assert_eq!(event.attributes["io.narsor.managed"], "true");

        let network = r#"{"Type":"network","Action":"connect","Actor":{"ID":"n","Attributes":{}}}"#;
        assert_eq!(parse_container_event(network), None);
        assert_eq!(parse_container_event("not json"), None);
    }

    /// Podman names the events differently; followers see Docker's names.
    #[test]
    fn a_podman_events_line_reads_with_dockers_event_names() {
        let args = strings(container_events_args(
            ContainerEngine::Podman,
            "io.narsor.managed=true",
        ));
        assert!(args.starts_with(&["events".into(), "--format".into(), "json".into()]));
        for event in ["event=start", "event=died", "event=remove", "event=oom"] {
            assert!(args.contains(&event.to_string()), "{event}");
        }

        for (status, action) in [("died", "die"), ("remove", "destroy"), ("start", "start")] {
            let line = format!(
                r#"{{"ID":"abc","Image":"narsor-task:1","Name":"narsor-local-1","Status":"{status}","Time":"2026-12-23T10:00:00Z","Type":"container","Attributes":{{"io.narsor.managed":"true","image":"narsor-task:1"}}}}"#
            );
            let event = parse_container_event(&line).expect("a container event");
            assert_eq!(event.action, action);
            assert_eq!(event.name, "narsor-local-1");
            assert_eq!(event.attributes["io.narsor.managed"], "true");
        }
    }

    /// A quiet stream that stays open still asks whether events are wanted,
    /// so its follower stops; a stream that cannot be read stops too.
    #[test]
    fn the_event_pump_stops_on_a_quiet_open_stream_and_on_a_read_error() {
        let event =
            r#"{"Type":"container","Action":"die","Actor":{"ID":"a","Attributes":{"name":"n"}}}"#;
        let (sender, lines) = mpsc::channel();
        sender.send(Ok(event.to_string())).unwrap();
        let mut seen = Vec::new();
        let end = pump_events(&lines, Duration::from_millis(10), &mut |event| {
            seen.push(event.map(|event| event.action));
            seen.len() < 2
        });
        assert_eq!(end, PumpEnd::Unwanted);
        assert_eq!(seen, [Some("die".to_string()), None]);
        drop(sender);

        let (sender, lines) = mpsc::channel();
        sender.send(Err(io::Error::other("broken pipe"))).unwrap();
        let end = pump_events(&lines, Duration::from_millis(10), &mut |_| true);
        assert_eq!(end, PumpEnd::Failed("broken pipe".into()));
    }

    #[test]
    fn inspect_and_remove_address_the_container_by_name() {
        assert_eq!(
            strings(inspect_container_args("narsor-task-1")),
            ["container", "inspect", "narsor-task-1"]
        );
        assert_eq!(
            strings(remove_container_args("narsor-task-1")),
            ["container", "rm", "--force", "--volumes", "narsor-task-1"]
        );
        assert_eq!(
            strings(container_logs_args("narsor-task-1", 50)),
            ["logs", "--tail", "50", "narsor-task-1"]
        );
    }

    fn inspected(status: &str, exit_code: i64) -> DockerResult<String> {
        Ok(format!(
            r#"[{{"Id":"abc","State":{{"Status":"{status}","Running":false,"ExitCode":{exit_code}}}}}]"#
        ))
    }

    #[test]
    fn inspect_output_maps_to_the_container_state() {
        let cases = [
            ("running", inspected("running", 0), ContainerState::Running),
            ("created", inspected("created", 0), ContainerState::Starting),
            (
                "exited",
                inspected("exited", 137),
                ContainerState::Exited(137),
            ),
            ("dead", inspected("dead", 1), ContainerState::Exited(1)),
            (
                "podman configured",
                inspected("configured", 0),
                ContainerState::Starting,
            ),
            (
                "podman stopped",
                inspected("stopped", 143),
                ContainerState::Exited(143),
            ),
            (
                "no such container",
                Err(classify_failure(
                    "docker container",
                    "Error response from daemon: No such container: narsor-task-1",
                )),
                ContainerState::Missing,
            ),
            (
                "unreachable daemon",
                Err(classify_failure(
                    "docker container",
                    "Cannot connect to the Docker daemon at unix:///var/run/docker.sock. \
                     Is the docker daemon running?",
                )),
                ContainerState::Unreachable(
                    "Cannot connect to the Docker daemon at unix:///var/run/docker.sock. \
                     Is the docker daemon running?"
                        .into(),
                ),
            ),
        ];
        for (case, output, expected) in cases {
            assert_eq!(container_state(output), Ok(expected), "{case}");
        }
    }

    #[test]
    fn stderr_of_a_failed_command_is_classified() {
        let cases = [
            (
                "Cannot connect to the Docker daemon at unix:///var/run/docker.sock. \
                 Is the docker daemon running?",
                "unreachable",
            ),
            (
                "failed to connect to the docker API at unix:///nonexist; check if the path \
                 is correct and if the daemon is running",
                "unreachable",
            ),
            (
                "Error response from daemon: No such image: narsor/task:abc",
                "missing",
            ),
            ("Error: No such object: narsor-task-1", "missing"),
            (
                "Error: narsor/task:abc: image not known",
                "missing",
            ),
            (
                "Error: unable to connect to Podman socket: dial unix /run/user/1000/podman/podman.sock",
                "unreachable",
            ),
            (
                "Error response from daemon: Conflict. The container name is already in use",
                "failed",
            ),
        ];
        for (stderr, expected) in cases {
            let kind = match classify_failure("docker run", stderr) {
                DockerError::Unreachable(_) => "unreachable",
                DockerError::Missing(_) => "missing",
                DockerError::Failed { .. } => "failed",
                other => panic!("unexpected {other:?}"),
            };
            assert_eq!(kind, expected, "{stderr}");
        }
    }

    #[test]
    fn availability_check_refuses_rootless_docker() {
        assert_eq!(
            parse_info(r#"{"version":"29.1.0","security":["name=seccomp,profile=builtin"]}"#),
            Ok("29.1.0".to_string())
        );
        assert_eq!(
            parse_info(
                r#"{"version":"29.1.0","security":["name=seccomp,profile=builtin","name=rootless"]}"#
            ),
            Err(DockerError::Rootless)
        );
        assert!(DockerError::Rootless.to_string().contains("Podman"));
    }

    #[test]
    fn a_docker_command_that_is_podman_is_recognised() {
        assert!(is_podman_shim("podman version 4.9.3\n"));
        assert!(!is_podman_shim("Docker version 29.1.0, build 1234567\n"));
        assert!(DockerError::PodmanShim
            .to_string()
            .contains("controller.local.engine: podman"));
    }

    #[test]
    fn podman_older_than_the_minimum_is_refused_naming_both_versions() {
        assert_eq!(
            parse_podman_info(r#"{"version":"4.9.3"}"#),
            Ok("4.9.3".to_string())
        );
        assert_eq!(
            parse_podman_info(r#"{"version":"5.0.0-rc1"}"#),
            Ok("5.0.0-rc1".to_string())
        );
        let too_old = parse_podman_info(r#"{"version":"4.3.1"}"#).unwrap_err();
        assert_eq!(
            too_old,
            DockerError::TooOld {
                found: "4.3.1".into(),
                needed: "4.4".into()
            }
        );
        let message = too_old.to_string();
        assert!(
            message.contains("4.3.1") && message.contains("4.4"),
            "{message}"
        );
    }

    #[test]
    fn podman_image_ids_get_dockers_prefix() {
        let hex = "a".repeat(64);
        let inspected = format!(r#"[{{"Id":"{hex}","Config":{{"Labels":{{"a":"b"}}}}}}]"#);
        assert_eq!(
            parse_image_inspect(&inspected).unwrap().id,
            format!("sha256:{hex}")
        );
        assert_eq!(image_id(&format!("sha256:{hex}")), format!("sha256:{hex}"));
    }

    #[test]
    fn the_skopeo_digest_must_be_a_sha256() {
        let digest = format!("sha256:{}", "b".repeat(64));
        assert_eq!(parse_skopeo_digest(&format!("{digest}\n")), Ok(digest));
        assert!(parse_skopeo_digest("sha256:short").is_err());
    }

    #[test]
    fn a_call_that_does_not_answer_in_time_is_killed_and_reads_as_unreachable() {
        let dir = std::env::temp_dir().join(format!("narsor-docker-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let program = dir.join("docker");
        // A `docker` that hangs, with a child that holds its pipes open.
        std::fs::write(&program, "#!/bin/sh\nsleep 30 &\nsleep 30\n").unwrap();
        std::fs::set_permissions(
            &program,
            std::os::unix::fs::PermissionsExt::from_mode(0o755),
        )
        .unwrap();
        let cli = DockerCli::with_program(
            &program,
            Duration::from_millis(200),
            Duration::from_millis(400),
        );

        let started = Instant::now();
        let short = cli.check_available();
        let long = cli.pull_image("debian:trixie-slim");
        let elapsed = started.elapsed();
        let _ = std::fs::remove_dir_all(&dir);

        assert!(
            matches!(&short, Err(DockerError::Unreachable(message))
                if message.contains("`docker --version` did not answer within 200ms")),
            "{short:?}"
        );
        assert!(
            matches!(&long, Err(DockerError::Unreachable(message))
                if message.contains("`docker pull` did not answer within 400ms")),
            "{long:?}"
        );
        assert!(elapsed < Duration::from_secs(5), "{elapsed:?}");
    }

    #[test]
    fn the_registry_digest_is_the_digest_of_the_root_descriptor() {
        let index = format!("sha256:{}", "a".repeat(64));
        let output = format!(
            r#"{{"mediaType":"application/vnd.oci.image.index.v1+json","digest":"{index}","size":9}}"#
        );

        assert_eq!(parse_manifest_digest(&output), Ok(index));
        assert!(parse_manifest_digest(r#"{"digest":"sha256:short"}"#).is_err());
        assert!(parse_manifest_digest("ERROR: not found").is_err());
    }

    /// Needs Docker with buildx and network access to Docker Hub.
    #[test]
    #[ignore = "reads a real registry"]
    fn reads_the_index_digest_of_a_public_tag_without_a_pull() {
        let digest = DockerCli::new(ContainerEngine::Docker)
            .registry_digest("docker.io/library/debian:trixie-slim")
            .unwrap();

        assert!(is_sha256(&digest), "{digest}");
    }

    /// Needs Podman 4.4 or newer, `skopeo`, and network access to Docker
    /// Hub. Run it as a non-root user to check rootless Podman, on an
    /// SELinux-enforcing host to check the bind mounts.
    #[test]
    #[ignore = "runs a real Podman"]
    fn a_rootless_podman_task_keeps_the_host_owner_and_its_removal_is_seen() {
        use std::os::unix::fs::MetadataExt as _;

        let podman = DockerCli::new(ContainerEngine::Podman);
        podman.check_available().expect("Podman is available");
        let image = "docker.io/library/debian:trixie-slim";
        podman.pull_image(image).unwrap();
        assert!(is_sha256(&podman.registry_digest(image).unwrap()));
        assert!(podman.daemon_id().unwrap().starts_with("podman-"));

        let storage = std::env::temp_dir().join(format!("narsor-podman-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&storage).unwrap();
        // SAFETY: plain id reads.
        let (uid, gid) = unsafe { (libc::getuid(), libc::getgid()) };
        let name = format!("narsor-podman-test-{}", uuid::Uuid::new_v4());
        let mut request = task_request();
        request.name = name.clone();
        request.image = image.into();
        request.user = UserIds { uid, gid };
        request.labels = BTreeMap::from([("io.narsor.test".into(), name.clone())]);
        request.mounts = vec![Mount {
            source: storage.clone(),
            target: storage.clone(),
            read_only: false,
        }];
        request.memory_dirs = vec![];
        request.workdir = Some(storage.clone());
        request.program = "/bin/sh".into();
        request.args = vec!["-c".into(), "touch written && sleep 30".into()];

        podman.run_container(&request).unwrap();
        let written = storage.join("written");
        let deadline = Instant::now() + Duration::from_secs(20);
        while !written.exists() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(100));
        }
        let owner = std::fs::metadata(&written).expect("the task wrote its file");

        let follower = podman.clone();
        let label = format!("io.narsor.test={name}");
        let events = std::thread::spawn(move || {
            let mut seen = Vec::new();
            let started = Instant::now();
            let _ = follower.follow_container_events(&label, &mut |event| {
                if let Some(event) = event {
                    seen.push(event.action);
                }
                !seen.iter().any(|action| action == "destroy")
                    && started.elapsed() < Duration::from_secs(30)
            });
            seen
        });
        std::thread::sleep(Duration::from_secs(1));
        podman.remove_container(&name).unwrap();
        let seen = events.join().unwrap();
        let state = podman.inspect_container(&name).unwrap();
        let _ = std::fs::remove_dir_all(&storage);

        assert_eq!((owner.uid(), owner.gid()), (uid, gid));
        assert!(seen.iter().any(|action| action == "destroy"), "{seen:?}");
        assert_eq!(state, ContainerState::Missing);
    }

    #[test]
    fn a_missing_docker_binary_reads_as_not_installed() {
        let error = spawn_failure(
            "podman",
            &io::Error::from(io::ErrorKind::NotFound),
            &["info"],
        );

        assert_eq!(error, DockerError::NotInstalled("podman".into()));
        assert!(error.to_string().contains("podman not found"));
    }
}
