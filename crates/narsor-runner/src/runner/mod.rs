//! The task runner: the existing Engine, run against one portable task
//! storage, reporting to a control plane it does not depend on (U3, KTD5).
//!
//! A runner is what a backend starts inside a task's isolated workload
//! (`narsor-runner …`, see [`cli`]). It owns exactly one task storage
//! ([`storage`]) and exactly one execution on it, and it is the only thing
//! that ever writes that execution. The control plane never sees the files;
//! it sees [`RunnerSnapshot`]s — cursors and summaries — and relays owner
//! input and conversation pages through the runner protocol (KTD3, KTD4).
//!
//! # One run of a runner process
//!
//! 1. **Lock** the storage ([`storage::TaskStorage::lock`]).
//! 2. **Read the launch spec** — the mounted file the controller hands in,
//!    or the copy on storage — and its workflow definition snapshot. The
//!    definition is never looked up again anywhere (R18).
//! 3. **Check the base image** against its contract ([`preflight`], R22)
//!    and make the mounted secrets reachable ([`secrets`], R19). Either
//!    failing stops the runner before any work with a diagnosable
//!    [`RunnerProblem`] reported to the control plane.
//! 4. **Initialize** the storage once ([`init`], R39): copy the spec, clone
//!    the pinned commit into empty storage, write the marker. A resumed
//!    storage is never cloned again.
//! 5. **Assemble the conductor** ([`conductor`]); it is attached to the
//!    Engine once its harness is usable in this environment, and until then
//!    a failed step goes to the owner as it is.
//! 6. **Decide how to continue** (below), ask the control plane once,
//!    without waiting, which default harness to follow, then run the
//!    Engine while a control loop reports snapshots, long-polls for
//!    directives, input, page requests and materials (U9), and renews the
//!    credential.
//!
//! # The default harness follows the installation's (U7)
//!
//! The harness the task was created with is only its fallback. Every
//! control-plane answer may carry the installation's default as it applies
//! to the task ([`TaskDefaultHarness`]), and the runner applies it before
//! anything else in that answer: a harness its backend runs and whose
//! binary is on this environment's `PATH` becomes the runner's live harness
//! — what the next agent action without a `harness:` of its own and the
//! next conductor invocation run on — and is kept on storage, so a resumed
//! runner starts on it. One it cannot switch to leaves the live harness as
//! it is, and the snapshot says why ([`HarnessUnavailable`]) until an answer
//! names one it can run. An answer without the field changes nothing. An
//! action under way is never switched: the Engine reads the default once,
//! when an action starts (R16a).
//!
//! # Unexpected loss needs an explicit decision (R13)
//!
//! Ordinary local recovery ([`crate::engine::reconcile`]) turns an
//! action that was in flight into `Unknown`, and an explicit recovery then
//! starts that action again. Neither may happen just because a workload came
//! back: the control plane decides. The runner tells the two situations
//! apart from its own storage and learns the decision from the control
//! plane:
//!
//! * every incarnation writes an open [`storage::SessionRecord`] when it
//!   starts working and closes it only when it stops at a safe point. An
//!   open record found at start-up is the storage's testimony that the
//!   previous incarnation stopped unexpectedly;
//! * the control plane tells a runner, with every poll and snapshot answer,
//!   which `start` or `resume` launched it
//!   ([`crate::controller_client::RunnerLaunchView::authorized_by`]) and
//!   who issued it (`authorized_by_actor`): the owner, or the control
//!   plane's resume policy after it counted the loss. A controller never
//!   relaunches a lost workload on its own (KTD2), so a new incarnation
//!   launched at a newer generation by such a command *is* the decision,
//!   recorded where only the control plane can write it.
//!
//! So after an unclean stop the runner touches nothing until it reaches the
//! control plane. Authorized, it reconciles, and when an action was in
//! flight it starts that action again through an ordinary explicit recovery
//! (D24's idempotency key changes with the new attempt), noting in the
//! history whether the owner or the resume policy decided. The actor words
//! only that note: the authorization is the command alone. Not authorized —
//! the same incarnation restarted, or nothing says anyone decided — it
//! reports [`RunnerProblem`] `owner_decision_required` and exits without
//! having changed a byte of work state. A clean stop (pause at a safe point)
//! needs no decision: the resumed incarnation simply continues.
//!
//! # Offline is normal (R5, R14)
//!
//! Work never waits for the control plane, except for that one decision.
//! Reports that fail are not queued for replay: the next attempt builds a
//! fresh snapshot from storage, so a reconnect reports the latest cursor
//! once, and nothing is ever re-executed to produce it. The usage limits the
//! harnesses report ([`usage`], R8) are sent once, the latest of each
//! harness only, one at a time, and dropped when that fails.

mod backoff;
pub mod cli;
mod commands;
mod conductor;
pub mod home;
pub mod init;
mod materials;
mod operations;
pub mod preflight;
pub mod profile;
mod reader;
mod runner_state;
pub mod secrets;

#[cfg(test)]
mod session_tests;
mod snapshot;
pub mod storage;
mod task_git;
mod usage;
mod workspaces;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use chrono::Utc;
use tokio::sync::broadcast;
use tokio::task::JoinHandle;
use tokio::time::Instant;

use crate::api::ClientError;
use crate::conductor::LiveHarness;
use crate::controller_client::{
    ConversationPageRequest, DeliveredInput, DeliveredOperatorCommand, ExecutionDetailsRequest,
    ExecutionEventsRequest, ExecutionStateRequest, RunnerClient, RunnerDirective, RunnerLaunchView,
    RunnerPollQuery, RunnerPollResponse, RunnerSnapshotResponse, TaskDefaultHarness,
    SNAPSHOT_TOO_LARGE,
};
use crate::domain::runner_snapshot::RunnerSnapshot;
use crate::domain::{
    AnsweredBy, EventData, ExecutionStatus, LaunchDefinitionError, RepositoryInfo, TaskId,
    TaskLaunchSpec, TaskRepositorySource, WorkflowDefinition, WorkflowExecution, Workspace,
    WorkspaceRepository,
};
use crate::engine::{reconcile, ReconciliationOutcome};
use crate::engine::{
    Engine, EngineError, HumanInputDelivery, OwnerMessage, Recovery, UsageReporter,
};
use crate::persistence::PersistenceError;
use crate::workspace::conductor_repos::{RepoDirs, RepoSite, RepositoryOps, RepositoryTokens};
use crate::workspace::{GitAccess, WorkspaceError};
use home::CLAUDE_CONFIG_DIR_ENV;
use narsor_protocol::controller::{
    CommandActor, HarnessUnavailable, OwnerCommand, ResumeMessage, RunnerProblem,
};
use narsor_protocol::launch::unrunnable_launch_spec_version;
use narsor_shared::component_start::{self, StartScripts};
use narsor_shared::masking::Masker;
use runner_state::{AttemptModel, RunnerState};

pub use home::{HarnessHome, HomeMode};
pub use init::{initialize, GitClone, Initialization, SshHostKeys};
pub use preflight::{BaseImageContract, ContractViolation};
pub use secrets::{MountedSecrets, ProcessEnvironment, SecretGrant};
pub use storage::{SessionRecord, TaskStorage};

/// Variable naming the directory of delivered materials (U9).
pub const MATERIALS_ENV: &str = "NARSOR_MATERIALS_DIR";
/// Variable naming the outbox, whose folders are published to the owner.
pub const OUTBOX_ENV: &str = "NARSOR_OUTBOX_DIR";

/// Problem code: the base image breaks the runner contract (R22).
pub const PROBLEM_BASE_IMAGE: &str = "base_image_contract";
/// Problem code: the launch spec or its definition snapshot is unusable.
pub const PROBLEM_LAUNCH_SPEC: &str = "launch_spec_invalid";
/// Problem code: a referenced secret is not mounted or not deliverable.
pub const PROBLEM_SECRET: &str = narsor_protocol::controller::RUNNER_PROBLEM_SECRET_UNAVAILABLE;
/// Problem code: the storage could not be initialized (clone, marker).
pub const PROBLEM_INITIALIZATION: &str = "initialization_failed";
/// Problem code: a component could not prepare the container: its files are
/// not the approved ones, or its `start` script failed.
pub const PROBLEM_COMPONENT_START: &str = "component_start_failed";
/// Problem code: a read-only runner could not open the storage to read it.
pub const PROBLEM_READER_UNAVAILABLE: &str = "reader_unavailable";
/// Problem code: the storage was left by an unexpected stop and no start or
/// resume (the owner's or the resume policy's, D58) authorizes this
/// incarnation to recover it (R13).
pub const PROBLEM_OWNER_DECISION: &str = "owner_decision_required";

/// The runner's comment on the recovery of a step a stop cut mid-pass:
/// whether its last action had an effect is not known.
const RESUME_OF_A_CUT_STEP: &str =
    "owner resume of a step that was cut while it ran; its effect is unknown";

/// Everything that can stop a runner.
#[derive(Debug, thiserror::Error)]
pub enum RunnerError {
    /// A filesystem operation failed.
    #[error("I/O error on '{path}': {source}")]
    Io {
        /// Where.
        path: PathBuf,
        /// What the OS said.
        #[source]
        source: std::io::Error,
    },
    /// The Claude Code profile could not be brought into the work directory.
    #[error("Claude profile preparation failed: {0}")]
    Profile(String),
    /// The Engine's store failed.
    #[error(transparent)]
    Persistence(#[from] PersistenceError),
    /// The Engine refused.
    #[error(transparent)]
    Engine(#[from] EngineError),
    /// Cloning the workspace failed.
    #[error("could not clone the pinned workspace: {0}")]
    Workspace(#[from] WorkspaceError),
    /// Cloning the workspace cannot work as the task is set up (a host key
    /// refused, no `ssh` in the image); the text says what to do.
    #[error("could not clone the pinned workspace: {0}")]
    GitClone(String),
    /// Another runner holds the storage.
    #[error("task storage '{0}' is in use by another runner")]
    StorageBusy(PathBuf),
    /// A read-only runner found a storage no runner ever worked on.
    #[error("task storage '{0}' was never initialized by a runner")]
    StorageNotInitialized(PathBuf),
    /// The storage belongs to something else, or is not empty.
    #[error("task storage cannot be used: {0}")]
    ForeignStorage(String),
    /// A secret cannot be delivered.
    #[error("secret '{name}' cannot be delivered: {detail}")]
    Secret {
        /// The reference name.
        name: String,
        /// Why.
        detail: String,
    },
    /// No usable launch spec.
    #[error("no usable launch spec: {0}")]
    LaunchSpec(String),
    /// The definition snapshot is unusable.
    #[error(transparent)]
    Definition(#[from] LaunchDefinitionError),
    /// The storage holds more than the one execution a task has.
    #[error("task storage holds several executions ({0}); a task has exactly one")]
    SeveralExecutions(String),
}

impl RunnerError {
    pub(crate) fn io(path: impl AsRef<Path>, source: std::io::Error) -> Self {
        Self::Io {
            path: path.as_ref().to_path_buf(),
            source,
        }
    }
}

impl From<narsor_shared::home_files::FileError> for RunnerError {
    fn from(error: narsor_shared::home_files::FileError) -> Self {
        Self::io(error.path, error.source)
    }
}

/// How a runner process ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunnerExit {
    /// Stopped at an acknowledged safe point for a pause; compute may go.
    PausedAtSafePoint,
    /// The control plane said stop (paused or archived task).
    Stopped {
        /// Whether no work was in flight when it stopped.
        clean: bool,
    },
    /// It could not work; the problem was reported when the control plane
    /// was reachable.
    Problem(RunnerProblem),
}

/// What the step moves queued for a launch came to.
enum StartupMoves {
    /// None was queued.
    None,
    /// All were applied; the pass started.
    Applied,
    /// One was refused: no step starts.
    Refused,
}

/// Longest wait for the launch view before a clean restart resumes.
const CLEAN_LAUNCH_WAIT: Duration = Duration::from_secs(5);

/// Timing of the control channel; tests shorten it.
#[derive(Debug, Clone)]
pub struct RunnerTiming {
    /// Long-poll wait asked for (the server caps it).
    pub poll_wait: Duration,
    /// Shortest delay between attempts after a failure.
    pub retry_min: Duration,
    /// Longest delay between attempts after failures.
    pub retry_max: Duration,
    /// Least time between two change-driven snapshots.
    pub report_interval: Duration,
    /// A snapshot is sent at least this often, changed or not.
    pub heartbeat: Duration,
    /// Renew the credential this long before it expires.
    pub renew_margin: Duration,
    /// How long a runner that cannot work keeps trying to report why.
    pub problem_report_deadline: Duration,
    /// Longest wait for the launch view before a clean restart resumes.
    pub clean_launch_wait: Duration,
}

impl Default for RunnerTiming {
    fn default() -> Self {
        Self {
            poll_wait: Duration::from_secs(25),
            retry_min: Duration::from_millis(500),
            retry_max: Duration::from_secs(30),
            report_interval: Duration::from_secs(1),
            heartbeat: Duration::from_secs(30),
            renew_margin: Duration::from_secs(5 * 60),
            problem_report_deadline: Duration::from_secs(120),
            clean_launch_wait: CLEAN_LAUNCH_WAIT,
        }
    }
}

/// Everything a runner process is started with.
#[derive(Debug, Clone)]
pub struct RunnerConfig {
    /// The task this runner works for.
    pub task_id: TaskId,
    /// Where the task storage is mounted.
    pub storage: PathBuf,
    /// The content digest of the launch spec the controller checked
    /// (`--launch-digest`): what a fetched spec, and the storage's copy,
    /// must recompute to. Required on the first start, when the spec is
    /// fetched.
    pub launch_digest: Option<String>,
    /// The identity of the environment the controller assembled
    /// (`--environment-digest`): what the environment of a spec the
    /// controller assembles must have, fetched or on storage.
    pub environment_digest: Option<String>,
    /// The control plane's base URL.
    pub control_plane: String,
    /// The read-only file holding this incarnation's credential.
    pub credential_file: PathBuf,
    /// The read-only directory of mounted secrets, one file per reference.
    pub secrets_dir: Option<PathBuf>,
    /// Mounted secrets the backend grants beside the ones the environment
    /// names (`--deliver-secret`).
    pub secret_grants: Vec<secrets::SecretGrant>,
    /// Which HOME and harness configuration every action sees.
    pub harness_home: HarnessHome,
    /// The mounted directory of each component whose files and `start`
    /// script the task gets, in the order the scripts run
    /// ([`narsor_shared::component_start`]).
    pub component_start: Vec<PathBuf>,
    /// The image of the task is not the one of the active catalogue version,
    /// so a `start` script can be newer than the tools in it.
    pub image_outdated: bool,
    /// Runner configuration's extra command-line arguments, keyed by harness.
    pub agent_args: narsor_exec::config::AgentArgs,
    /// The model tier and effort the conductor runs with.
    pub conductor_profile: narsor_exec::conductor::ConductorProfile,
    /// This incarnation's identity, the one its credential is bound to.
    pub incarnation: String,
    /// Control-channel timing.
    pub timing: RunnerTiming,
    /// The base-image contract to check.
    pub contract: BaseImageContract,
    /// Only answer reads of the storage and change nothing on it ([`reader`]).
    pub read_only: bool,
    /// Clone a Git workspace with none of the user's own git setup, only
    /// its pinned credential ([`GitAccess::PinnedOnly`]).
    pub pinned_git_credential_only: bool,
    /// The SSH host keys the controller recorded for the task's repository
    /// hosts, where Narsor owns them; `None` leaves them to the user's own
    /// SSH setup.
    pub ssh_host_keys: Option<init::SshHostKeys>,
}

/// Runs one runner process to its end.
///
/// `apply_environment` is called once, after the secrets are materialized
/// and before any work starts, with the variables every action's child
/// process must inherit (the private HOME, `env`-delivered secrets) and the
/// ones it must not. It is
/// a callback because only the process's entry point may change its
/// environment; library code never does.
pub async fn run(
    config: RunnerConfig,
    apply_environment: impl FnOnce(&ProcessEnvironment),
) -> Result<RunnerExit, RunnerError> {
    if config.read_only {
        return reader::run(config).await;
    }
    let link = Link::new(&config);
    work(config, link, apply_environment).await
}

/// [`run`] of a working runner, over `link`.
async fn work(
    config: RunnerConfig,
    mut link: Link,
    apply_environment: impl FnOnce(&ProcessEnvironment),
) -> Result<RunnerExit, RunnerError> {
    let storage = TaskStorage::new(&config.storage);
    let _lock = storage.lock()?;
    let store = storage.store();

    let LoadedSpec { spec, replacement } = match load_spec(&config, &storage, &mut link).await {
        Ok(loaded) => loaded,
        Err(error) => {
            return Ok(report_problem(
                &storage,
                &mut link,
                &config.timing,
                PROBLEM_LAUNCH_SPEC,
                error,
            )
            .await)
        }
    };
    // This build reads a stored-only spec version (its history and reader
    // workloads still work) but never runs it.
    if let Some(problem) = unrunnable_launch_spec_version(u64::from(spec.version)) {
        return Ok(report_problem(
            &storage,
            &mut link,
            &config.timing,
            PROBLEM_LAUNCH_SPEC,
            problem,
        )
        .await);
    }
    // A controller spec reaches a runner only with the environment its
    // controller assembled and the server pinned.
    let Some(pinned_environment) = spec.pinned_environment().cloned() else {
        return Ok(report_problem(
            &storage,
            &mut link,
            &config.timing,
            PROBLEM_LAUNCH_SPEC,
            "the launch spec carries no environment yet".to_string(),
        )
        .await);
    };
    let definition = match spec.definition() {
        Ok(definition) => Arc::new(definition),
        Err(error) => {
            return Ok(report_problem(
                &storage,
                &mut link,
                &config.timing,
                PROBLEM_LAUNCH_SPEC,
                error,
            )
            .await)
        }
    };

    storage.prepare()?;
    let violations = config.contract.check(&storage.home_dir());
    if !violations.is_empty() {
        let message = format!(
            "the base image does not meet the runner contract: {}",
            violations
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join("; ")
        );
        return Ok(report_problem(
            &storage,
            &mut link,
            &config.timing,
            PROBLEM_BASE_IMAGE,
            message,
        )
        .await);
    }

    let secrets =
        MountedSecrets::new(config.secrets_dir.clone()).with_grants(config.secret_grants.clone());
    let private_home = storage.home_dir();
    let home = (config.harness_home.mode == HomeMode::Private).then_some(private_home.as_path());
    let mut environment = match secrets.materialize(&pinned_environment, home) {
        Ok(environment) => environment,
        Err(error) => {
            return Ok(
                report_problem(&storage, &mut link, &config.timing, PROBLEM_SECRET, error).await,
            )
        }
    };
    // Where the task finds its materials and leaves documents for its
    // owner (U9) — both on task storage, outside the workspace.
    environment.task.push((
        MATERIALS_ENV.to_string(),
        storage.materials_dir().display().to_string(),
    ));
    environment.task.push((
        OUTBOX_ENV.to_string(),
        storage.outbox_dir().display().to_string(),
    ));
    match harness_variables(&config.harness_home, &storage) {
        Ok(variables) => environment.task.extend(variables),
        Err(error) => {
            return Ok(report_problem(
                &storage,
                &mut link,
                &config.timing,
                PROBLEM_INITIALIZATION,
                error.to_string(),
            )
            .await)
        }
    }
    if let Err(problem) = run_component_start(&config, &private_home, &environment).await {
        return Ok(report_problem(
            &storage,
            &mut link,
            &config.timing,
            PROBLEM_COMPONENT_START,
            problem,
        )
        .await);
    }
    // Before the workspace is cloned: the clone is the task's first git
    // operation and must see what every later one sees — the private HOME
    // with its file-delivered SSH keys and what the components copied there
    // (`.gitconfig`), and the `env`-delivered tokens a credential helper reads.
    apply_environment(&environment);

    let git = init::GitClone {
        access: if config.pinned_git_credential_only {
            GitAccess::PinnedOnly {
                home: private_home.clone(),
            }
        } else {
            GitAccess::User
        },
        host_keys: config.ssh_host_keys.clone(),
        local_remotes_for_tests: false,
    };
    if let Err(error) = initialize(
        &storage,
        &store,
        &config.task_id,
        &spec,
        replacement.as_ref(),
        &secrets,
        &git,
    ) {
        return Ok(report_problem(
            &storage,
            &mut link,
            &config.timing,
            PROBLEM_INITIALIZATION,
            error,
        )
        .await);
    }
    let task_git = match set_task_git(&storage, &spec, &secrets, &git) {
        Ok(task_git) => Arc::new(task_git),
        Err(error) => {
            let problem = match error {
                RunnerError::Secret { .. } => PROBLEM_SECRET,
                _ => PROBLEM_INITIALIZATION,
            };
            return Ok(report_problem(&storage, &mut link, &config.timing, problem, error).await);
        }
    };

    let mut session = assemble_session(
        &config,
        storage,
        link,
        &spec,
        definition,
        |engine, _| engine,
        |engine, storage, harness, definition| {
            conductor::ConductorHost::assemble(
                engine,
                storage,
                harness,
                definition,
                config.agent_args.clone(),
                config.conductor_profile.clone(),
            )
        },
    );
    session
        .operations
        .set_repository_ops(operations::repository_ops(git.access, &environment.secrets));
    session.operations.set_task_git(task_git);
    session.begin(&spec).await
}

/// Runs the `start` scripts of the components with their files, at every
/// start of a working runner. The error is for the owner of the task.
async fn run_component_start(
    config: &RunnerConfig,
    private_home: &Path,
    environment: &ProcessEnvironment,
) -> Result<(), String> {
    if config.component_start.is_empty() {
        return Ok(());
    }
    if config.harness_home.mode == HomeMode::Host {
        return Err("the 'start' scripts of components need the private HOME".to_string());
    }
    let mut masker = Masker::default();
    for (_, value) in &environment.secrets {
        masker.add_value(value.expose());
    }
    if let Some(dir) = &config.secrets_dir {
        masker.add_directory(dir);
    }
    if let Ok(credential) = std::fs::read_to_string(&config.credential_file) {
        masker.add_value(credential.trim_end());
    }
    let scripts = StartScripts {
        mounts: config.component_start.clone(),
        home: private_home.to_path_buf(),
        work_dir: std::env::temp_dir(),
        path: std::env::var("PATH").unwrap_or_default(),
        masker,
        remedy: if config.image_outdated {
            format!(
                "The script is newer than the image of this task: refresh the environment of \
                 the task (narsor-cli task refresh-env {})",
                config.task_id
            )
        } else {
            "The image is that of the active catalogue version: restore the previous version of \
             the catalogue, or approve a corrected script"
                .to_string()
        },
        time_limit: component_start::TIME_LIMIT,
    };
    tokio::task::spawn_blocking(move || scripts.run())
        .await
        .map_err(|error| format!("the 'start' scripts of components stopped: {error}"))?
        .map_err(|problem| problem.to_string())
}

/// Writes the task's git access into its repositories and the conductor's
/// clones of them ([`task_git`]), and returns it for later clones.
fn set_task_git(
    storage: &TaskStorage,
    spec: &TaskLaunchSpec,
    secrets: &MountedSecrets,
    git: &init::GitClone,
) -> Result<task_git::TaskGit, RunnerError> {
    let secret_file = |reference: &crate::domain::SecretReference| secrets.file(reference);
    let inputs = task_git::TaskGitInputs::mounted(&secret_file, git.known_hosts(storage)?);
    let task_git = task_git::TaskGit::prepare(
        storage,
        spec,
        &inputs,
        Arc::new(crate::workspace::GitConfigFile),
    )?;
    task_git.apply(storage, &repository_sites(storage, spec))?;
    Ok(task_git)
}

/// The Git repositories of the task, as the conductor's repository
/// operations see them. A folder copied from this machine has no remote to
/// clone or push to, so it is not among them.
fn repository_sites(storage: &TaskStorage, spec: &TaskLaunchSpec) -> Vec<RepoSite> {
    spec.workspace
        .repositories
        .iter()
        .filter_map(|repository| match &repository.source {
            TaskRepositorySource::Git(identity) => Some(RepoSite {
                name: repository.name.clone(),
                remote_url: identity.remote_url.clone(),
                workspace_dir: storage.repository_dir(&repository.name),
                task_branches: [repository.branch.clone(), identity.git_ref.clone()]
                    .into_iter()
                    .flatten()
                    .collect(),
            }),
            TaskRepositorySource::Local { .. } => None,
        })
        .collect()
}

/// Assembles the work phase of one runner process: the usage forwarder,
/// the engine given it as its usage reporter, the conductor around
/// the engine, and the session holding them all.
///
/// [`run`] and the in-process tests assemble their session here, so the
/// tests drive the wiring [`run`] does. `customize` gets the engine before
/// anything else holds it, with the reporter it was given — the tests
/// register their own agent there — and `conductor` builds the conductor
/// host.
fn assemble_session(
    config: &RunnerConfig,
    storage: TaskStorage,
    link: Link,
    spec: &TaskLaunchSpec,
    definition: Arc<WorkflowDefinition>,
    customize: impl FnOnce(Engine, &Arc<dyn UsageReporter>) -> Engine,
    conductor: impl FnOnce(
        &Arc<Engine>,
        &TaskStorage,
        Arc<LiveHarness>,
        &Arc<WorkflowDefinition>,
    ) -> conductor::ConductorHost,
) -> Session {
    let usage = usage::UsageForwarder::new();
    let reporter: Arc<dyn UsageReporter> = usage.clone();
    let harness = Arc::new(LiveHarness::new(starting_harness(&storage, spec)));
    let readings_changed = Arc::new(tokio::sync::Notify::new());
    let workspaces = Arc::new(workspaces::WorkspaceTracker::new(
        &storage,
        &spec.workspace,
        Arc::clone(&readings_changed),
    ));
    let engine = Engine::new(storage.store())
        .with_agent_args(config.agent_args.clone())
        .with_usage_reporter(Arc::clone(&reporter))
        .with_reading_notifier({
            let readings_changed = Arc::clone(&readings_changed);
            Arc::new(move || readings_changed.notify_one())
        })
        .with_default_harness_source(harness.clone())
        .with_task_labels(spec.ticket.clone(), spec.title.clone())
        .with_workspace_values(workspaces.clone());
    let engine = Arc::new(customize(engine, &reporter));

    let conductor = conductor(&engine, &storage, Arc::clone(&harness), &definition);
    let mut operations = operations::Operations::new();
    if let Some(endpoint) = conductor.chat_endpoint() {
        operations.adopt(endpoint);
    }
    operations.set_repositories(
        repository_sites(&storage, spec),
        RepoDirs {
            clones: storage.conductor_own_dir(),
            mirrors: storage.push_mirrors_dir(),
        },
        RepositoryOps::new(GitAccess::User, RepositoryTokens::none()),
    );
    Session {
        storage,
        engine,
        conductor,
        harness,
        harness_unavailable: None,
        report_forced: false,
        definition,
        workspaces,
        incarnation: config.incarnation.clone(),
        timing: config.timing.clone(),
        link,
        cache: snapshot::ConversationCache::default(),
        usage,
        readings_changed,
        usage_sender: None,
        execution_id: None,
        directive: RunnerDirective::Continue,
        pass: None,
        outbox_due: true,
        material_failures: 0,
        material_retry_at: None,
        title_wanted: spec.title.is_none(),
        startup_commands: Vec::new(),
        launching: false,
        launch_comment_wanted: false,
        starting: true,
        attempt: None,
        state_written: None,
        operations,
    }
}

/// The variables that point the harnesses at their configuration: the
/// directories the backend configured and, with a Claude profile source,
/// the work directory the profile was merged into for this start.
fn harness_variables(
    home: &HarnessHome,
    storage: &TaskStorage,
) -> Result<Vec<(String, String)>, RunnerError> {
    let mut variables = home.variables();
    let work = profile::prepare_claude_profile(
        home,
        &storage.home_dir(),
        &storage.claude_profile_base_dir(),
    )?;
    // A configured directory is already among the variables.
    if let Some(work) = work.filter(|_| home.claude_config_dir.is_none()) {
        variables.push((
            CLAUDE_CONFIG_DIR_ENV.to_string(),
            work.display().to_string(),
        ));
    }
    Ok(variables)
}

/// The harness a runner starts on (U7): the default this storage last
/// switched to, else the one the task was created with, until the control
/// plane names another.
fn starting_harness(storage: &TaskStorage, spec: &TaskLaunchSpec) -> String {
    let applied = storage.applied_harness().unwrap_or_else(|error| {
        tracing::warn!(%error, "the harness last switched to cannot be read; using the task's");
        None
    });
    applied.unwrap_or_else(|| {
        spec.pinned_environment()
            .map(|environment| environment.harness.clone())
            .unwrap_or_default()
    })
}

/// The launch spec a working runner goes on with, and whether it replaces
/// the storage's copy.
#[derive(Debug)]
struct LoadedSpec {
    spec: TaskLaunchSpec,
    replacement: Option<AcceptedReplacement>,
}

/// What the controller pinned a launch to: the digest of the spec (of its
/// definition, for a spec whose environment the controller assembles) and,
/// for such a spec, the identity of its environment.
#[derive(Debug, Clone, Copy)]
pub struct LaunchPin<'a> {
    /// `--launch-digest`.
    pub launch: &'a str,
    /// `--environment-digest`.
    pub environment: Option<&'a str>,
}

impl LaunchPin<'_> {
    /// Refuses `spec` unless it is the pinned launch: it recomputes to the
    /// launch digest, and a spec whose environment the controller assembles
    /// carries an environment of exactly the pinned identity, which matches
    /// its content. The definition digest does not cover that environment,
    /// so a self-consistent one is no proof by itself: only the identity
    /// the controller passed is.
    pub fn check(&self, spec: &TaskLaunchSpec) -> Result<(), String> {
        spec.check_pinned_digest(self.launch)?;
        let identity = spec.environment_identity();
        if spec.is_controller_environment() {
            if self.environment.is_none() {
                return Err(
                    "the controller assembles this task's environment but passed no \
                     --environment-digest to check it with"
                        .to_string(),
                );
            }
            if identity.is_none() {
                return Err("the launch spec carries no environment".to_string());
            }
        }
        // A spec the server assembled is pinned by its digest; an
        // environment pin passed for one must still match.
        // R25: old-spec compatibility — remove when every task created
        // before Phase B is archived or refreshed; see
        // docs/follow-ups/2026-12-12-remove-server-assembled-environment.md
        match (self.environment, identity) {
            (Some(pinned), Some(identity)) if identity != pinned => Err(format!(
                "the launch spec's environment {identity} is not the pinned environment {pinned}"
            )),
            _ => Ok(()),
        }
    }
}

/// Proof that a served spec was accepted as an environment-only refresh of
/// the storage's copy: it is the pinned launch, its digest field and
/// environment identity match its content, and everything the task was
/// created with equals the copy. Only [`AcceptedReplacement::accept`] makes
/// one, and only with one does [`initialize`] replace the copy and move the
/// marker to the new launch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcceptedReplacement {
    /// Digest of the storage's copy the spec replaces.
    pub(crate) replaced_digest: String,
}

impl AcceptedReplacement {
    /// Accepts `served`, which the control plane serves for `pin`, as the
    /// replacement of `stored`, the storage's copy that misses the pin —
    /// the check a working runner makes before [`initialize`] replaces the
    /// copy.
    pub fn accept(
        stored: &TaskLaunchSpec,
        served: &TaskLaunchSpec,
        pin: LaunchPin<'_>,
    ) -> Result<Self, RunnerError> {
        check_served_spec(served, pin)?;
        // R25: old-spec compatibility — remove when every task created
        // before Phase B is archived or refreshed; see
        // docs/follow-ups/2026-12-12-remove-server-assembled-environment.md
        // A refresh made a controller spec of a spec the server assembled
        // (a controller spec converts to itself).
        let converted = served.is_environment_refresh_of(&stored.clone().into_controller_spec());
        if !served.is_environment_refresh_of(stored) && !converted {
            let problem = pin
                .check(stored)
                .err()
                .unwrap_or_else(|| format!("it already is the pinned launch {}", pin.launch));
            return Err(RunnerError::LaunchSpec(format!(
                "the storage's copy: {problem}"
            )));
        }
        Ok(Self {
            replaced_digest: stored.digest.clone(),
        })
    }
}

/// The task's launch spec: the storage's copy once it holds one, else the
/// one the control plane serves (R5, KTD3). Either must be the launch the
/// controller pinned ([`LaunchPin::check`]); the spec's own `digest` field
/// is never trusted alone. Nothing is written here: [`initialize`] copies a
/// fetched spec onto the storage.
///
/// A storage copy that misses the pin is the one exception: the task's
/// environment may have been refreshed since the storage was initialized.
/// The served spec is then accepted as an [`AcceptedReplacement`] when it
/// differs from the copy in its environment only; any other difference
/// refuses the copy as before.
async fn load_spec(
    config: &RunnerConfig,
    storage: &TaskStorage,
    link: &mut Link,
) -> Result<LoadedSpec, RunnerError> {
    let pin = config.launch_digest.as_deref().map(|launch| LaunchPin {
        launch,
        environment: config.environment_digest.as_deref(),
    });
    if let Some(stored) = storage.store().load_task_launch_spec(&config.task_id)? {
        let unchanged = |spec| LoadedSpec {
            spec,
            replacement: None,
        };
        let Some(pin) = pin else {
            return Ok(unchanged(stored));
        };
        if pin.check(&stored).is_ok() {
            return Ok(unchanged(stored));
        }
        let served = fetch_pinned_spec(link, &config.timing, pin).await?;
        let replacement = AcceptedReplacement::accept(&stored, &served, pin)?;
        return Ok(LoadedSpec {
            spec: served,
            replacement: Some(replacement),
        });
    }
    let pin = pin.ok_or_else(|| {
        RunnerError::LaunchSpec(
            "the task storage was never initialized and no --launch-digest was given to fetch \
             the spec with"
                .to_string(),
        )
    })?;
    let spec = fetch_pinned_spec(link, &config.timing, pin).await?;
    Ok(LoadedSpec {
        spec,
        replacement: None,
    })
}

/// The spec the control plane serves, accepted only when it is the pinned
/// launch and its digest field and environment identity match its content.
async fn fetch_pinned_spec(
    link: &mut Link,
    timing: &RunnerTiming,
    pin: LaunchPin<'_>,
) -> Result<TaskLaunchSpec, RunnerError> {
    let fetched = fetch_launch_spec(link, timing).await?;
    let spec: TaskLaunchSpec = serde_json::from_value(fetched).map_err(|error| {
        RunnerError::LaunchSpec(format!(
            "the control plane served a malformed spec: {error}"
        ))
    })?;
    check_served_spec(&spec, pin)?;
    Ok(spec)
}

/// Whether a spec the control plane served is the pinned launch and its
/// digest field and environment identity match its content.
fn check_served_spec(spec: &TaskLaunchSpec, pin: LaunchPin<'_>) -> Result<(), RunnerError> {
    pin.check(spec).map_err(|problem| {
        RunnerError::LaunchSpec(format!(
            "the control plane served a spec that is not the pinned launch: {problem}"
        ))
    })?;
    if !spec.digest_is_valid() {
        return Err(RunnerError::LaunchSpec(
            "the control plane served a spec whose digest field or environment identity does \
             not match its content"
                .to_string(),
        ));
    }
    Ok(())
}

/// Fetches the launch spec with the runner's credential, retrying with the
/// link's backoff (a refusal re-reads the credential file) until the
/// problem deadline passes. The spec is never logged.
async fn fetch_launch_spec(
    link: &mut Link,
    timing: &RunnerTiming,
) -> Result<serde_json::Value, RunnerError> {
    let deadline = Instant::now() + timing.problem_report_deadline;
    loop {
        let error = match link.spec_source() {
            Some(source) => match source.launch_spec().await {
                Ok(spec) => {
                    link.succeeded();
                    return Ok(spec);
                }
                Err(error) => error,
            },
            None => ClientError::Unauthorized,
        };
        link.failed(&error, timing);
        if link.next_attempt >= deadline {
            return Err(RunnerError::LaunchSpec(format!(
                "the control plane did not serve it: {error}"
            )));
        }
        tokio::time::sleep_until(link.next_attempt).await;
    }
}

/// Reports a problem that keeps the runner from working, for as long as
/// the deadline allows, and returns the matching exit.
///
/// The snapshot carries whatever the storage already holds — the
/// execution's real status and event cursor on a resumed storage — so the
/// report neither fabricates a state nor moves the cursor backwards.
async fn report_problem(
    storage: &TaskStorage,
    link: &mut Link,
    timing: &RunnerTiming,
    code: &str,
    detail: impl std::fmt::Display,
) -> RunnerExit {
    let problem = RunnerProblem {
        code: code.to_string(),
        message: detail.to_string(),
    };
    tracing::error!(code, message = %problem.message, "the runner cannot work");
    let store = storage.store();
    let existing = store
        .list_execution_ids()
        .ok()
        .and_then(|ids| ids.into_iter().next())
        .and_then(|id| store.load_execution(&id).ok());
    let event_cursor = existing
        .as_ref()
        .and_then(|execution| {
            store
                .event_log(&execution.id)
                .last_sequence()
                .ok()
                .flatten()
        })
        .unwrap_or(0)
        .max(storage.reported_cursor().unwrap_or(0));
    let observed_at = Utc::now();
    let snapshot = RunnerSnapshot {
        snapshot_sequence: storage.next_snapshot_sequence().unwrap_or(1),
        execution_status: existing
            .as_ref()
            .map_or(ExecutionStatus::Unknown, |execution| execution.status),
        execution_cursor: narsor_protocol::controller::ExecutionCursor {
            execution_id: existing.as_ref().map(|execution| execution.id.clone()),
            current_state: existing.and_then(|execution| execution.current_state),
            action_execution_id: None,
            current_action_type: None,
            current_decision_by: None,
        },
        event_cursor,
        pending_input: None,
        gate_watch: None,
        conversation: narsor_protocol::controller::ConversationAvailability::Unavailable {
            reason: problem.message.clone(),
        },
        timeline: None,
        safe_point: true,
        attention: snapshot::attention_items(None, Some(&problem), observed_at),
        problem: Some(problem.clone()),
        conductor_available: false,
        conductor_unavailable_reason: Some("the runner cannot work".to_string()),
        agent_session_resumable: false,
        default_harness_unavailable: None,
        workspaces: Vec::new(),
        generated_title: None,
        usage_wait: None,
        observed_at,
    };
    send_until(link, timing, &snapshot).await;
    RunnerExit::Problem(problem)
}

/// Reports `snapshot`; a snapshot that cannot be encoded fails like a
/// server error, so the link handles it as any other failed report.
///
/// The snapshot is sent whatever its size. When the control plane refuses it
/// as too large, the reason is logged here, for every caller; the caller
/// then fails the request as any other.
async fn send_snapshot(
    client: &RunnerClient,
    snapshot: &RunnerSnapshot,
) -> Result<RunnerSnapshotResponse, ClientError> {
    let request = snapshot
        .to_request()
        .map_err(|error| ClientError::Server(format!("cannot encode the snapshot: {error}")))?;
    let result = client.snapshot(&request).await;
    if let Err(ClientError::Request { code, message }) = &result {
        if code == SNAPSHOT_TOO_LARGE {
            tracing::warn!(
                code = %code,
                snapshot_sequence = snapshot.snapshot_sequence,
                event_cursor = snapshot.event_cursor,
                "the control plane refused the snapshot: {message}; \
                 the task's state is not reported until the snapshot is smaller or the \
                 control plane takes larger ones"
            );
        }
    }
    result
}

/// Sends `snapshot` until it is accepted or the problem deadline passes.
async fn send_until(link: &mut Link, timing: &RunnerTiming, snapshot: &RunnerSnapshot) -> bool {
    let deadline = Instant::now() + timing.problem_report_deadline;
    loop {
        if let Some(client) = link.client() {
            match send_snapshot(&client, snapshot).await {
                Ok(response) => {
                    link.succeeded();
                    link.launch = Some(response.launch);
                    return true;
                }
                Err(error) => link.failed(&error, timing),
            }
        } else {
            link.failed(&ClientError::Unauthorized, timing);
        }
        if link.next_attempt >= deadline {
            return false;
        }
        tokio::time::sleep_until(link.next_attempt).await;
    }
}

/// The future of one launch-spec fetch.
type LaunchSpecFetch = std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<serde_json::Value, ClientError>> + Send>,
>;

/// What serves the task's launch spec to a working runner's first start:
/// the [`RunnerClient`] in production. The seam lets tests answer, refuse
/// and count fetches without a server.
trait LaunchSpecSource: Send + Sync {
    fn launch_spec(&self) -> LaunchSpecFetch;
}

impl LaunchSpecSource for RunnerClient {
    fn launch_spec(&self) -> LaunchSpecFetch {
        let client = self.clone();
        Box::pin(async move { client.launch_spec().await })
    }
}

/// The control-plane side of one runner: credential, client and backoff.
struct Link {
    base_url: String,
    credential_file: PathBuf,
    client: Option<RunnerClient>,
    failures: u32,
    next_attempt: Instant,
    expires_at: Option<chrono::DateTime<Utc>>,
    /// The control plane refused the credential: renewing comes first, as
    /// it is the one call a credential that ran out may still make.
    renewal_wanted: bool,
    launch: Option<RunnerLaunchView>,
    /// Serves the launch spec instead of the client (tests only).
    spec_source: Option<Arc<dyn LaunchSpecSource>>,
}

impl Link {
    fn new(config: &RunnerConfig) -> Self {
        Self {
            base_url: config.control_plane.clone(),
            credential_file: config.credential_file.clone(),
            client: None,
            failures: 0,
            next_attempt: Instant::now(),
            expires_at: None,
            renewal_wanted: false,
            launch: None,
            spec_source: None,
        }
    }

    /// What the launch spec is fetched from: the client, reading the
    /// credential file when there is none yet.
    fn spec_source(&mut self) -> Option<Arc<dyn LaunchSpecSource>> {
        if let Some(source) = &self.spec_source {
            return Some(Arc::clone(source));
        }
        self.client()
            .map(|client| Arc::new(client) as Arc<dyn LaunchSpecSource>)
    }

    /// The client, reading the credential file when there is none yet.
    ///
    /// The file is read again after every refusal, so a controller that
    /// remounts a reissued credential (after a long outage outlived the old
    /// one) is picked up without a restart. The value is held in memory
    /// only: never logged, never written anywhere.
    fn client(&mut self) -> Option<RunnerClient> {
        if self.client.is_none() {
            match std::fs::read_to_string(&self.credential_file) {
                Ok(credential) => {
                    self.client = Some(RunnerClient::new(&self.base_url, credential.trim()));
                }
                Err(error) => {
                    tracing::warn!(
                        path = %self.credential_file.display(),
                        %error,
                        "the runner credential cannot be read"
                    );
                }
            }
        }
        self.client.clone()
    }

    fn ready(&self) -> bool {
        Instant::now() >= self.next_attempt
    }

    fn succeeded(&mut self) {
        self.failures = 0;
        self.next_attempt = Instant::now();
    }

    fn failed(&mut self, error: &ClientError, timing: &RunnerTiming) {
        if matches!(error, ClientError::Unauthorized) {
            // Expired, superseded or revoked: the control plane does not
            // say which. Work goes on regardless (R14); the file is read
            // again in case a newer credential was mounted, and a renewal
            // revives one that merely ran out.
            self.client = None;
            self.renewal_wanted = true;
        }
        self.failures = self.failures.saturating_add(1);
        let delay = backoff::retry_wait(
            timing,
            self.failures,
            backoff::retry_after(error),
            &mut backoff::random_unit,
        );
        self.next_attempt = Instant::now() + delay;
        tracing::debug!(%error, ?delay, "control plane unreachable or refusing; retrying later");
    }

    /// Renews the credential; a refusal or a failure is handled as in
    /// [`Link::failed`].
    async fn renew(&mut self, timing: &RunnerTiming) {
        let Some(client) = self.client() else {
            return;
        };
        match client.renew().await {
            Ok(renewed) => {
                self.succeeded();
                self.expires_at = Some(renewed.expires_at);
                self.renewal_wanted = false;
            }
            Err(error) => self.failed(&error, timing),
        }
    }

    fn renew_due(&self, margin: Duration) -> bool {
        self.renewal_wanted
            || self.expires_at.is_some_and(|expires| {
                let margin = chrono::Duration::from_std(margin).unwrap_or_default();
                Utc::now() + margin >= expires
            })
    }
}

/// The work phase of one runner process.
struct Session {
    storage: TaskStorage,
    engine: Arc<Engine>,
    conductor: conductor::ConductorHost,
    /// The harness agent actions without their own and the conductor run
    /// on, shared with both (U7).
    harness: Arc<LiveHarness>,
    /// The default harness the task cannot switch to, while it cannot.
    harness_unavailable: Option<HarnessUnavailable>,
    /// A snapshot must go out even if nothing else changed: what it says
    /// about the default harness did.
    report_forced: bool,
    definition: Arc<WorkflowDefinition>,
    /// The headers of the task's workspaces, with the git state read after
    /// the last step.
    workspaces: Arc<workspaces::WorkspaceTracker>,
    incarnation: String,
    timing: RunnerTiming,
    link: Link,
    cache: snapshot::ConversationCache,
    /// The usage limits the engine's harnesses report, on their way to the
    /// control plane; the loop only drives it.
    usage: Arc<usage::UsageForwarder>,
    /// What sends the usage reports in place of the link's client; `None`
    /// in production, a test double in the tests.
    usage_sender: Option<Arc<dyn usage::UsageSender>>,
    /// Told when tokens or cost a harness reported reached the timeline
    /// file: the snapshot is out of date.
    readings_changed: Arc<tokio::sync::Notify>,
    execution_id: Option<String>,
    directive: RunnerDirective,
    pass: Option<JoinHandle<Result<WorkflowExecution, EngineError>>>,
    /// Whether the outbox should be looked at: at start and after every
    /// engine pass, the only times the task can have left something there.
    outbox_due: bool,
    /// Consecutive material deliveries that failed, and when to try again:
    /// until then the poll defers materials (U9).
    material_failures: u32,
    material_retry_at: Option<Instant>,
    /// The operator typed no title and the conductor has not been asked for
    /// one yet in this incarnation.
    title_wanted: bool,
    /// The operator commands the first answer of the control plane carried:
    /// one that moves the execution to another step is carried out before
    /// any pass starts, so the step it leaves never runs first.
    startup_commands: Vec<DeliveredOperatorCommand>,
    /// The commands carried out now come before the launch's first pass:
    /// they start none of their own.
    launching: bool,
    /// Whether the move being settled at the launch is the last one, the
    /// only one that takes the comment left on the pause.
    launch_comment_wanted: bool,
    /// The runner has not finished deciding how to continue (R11).
    starting: bool,
    /// The model and effort of the attempt's harness session now running,
    /// from `AgentSessionStarted` until the attempt ends.
    attempt: Option<AttemptModel>,
    /// What the runner-state file says now: it is written only when the
    /// state differs.
    state_written: Option<RunnerState>,
    /// The endpoint the conductor calls operations on during a chat turn
    /// (U4).
    operations: operations::Operations,
}

/// How the work on this storage continues.
enum Continuation {
    /// No execution exists yet: start it.
    Fresh,
    /// The last incarnation stopped cleanly (or none ever ran): go on.
    Clean,
    /// The last incarnation stopped unexpectedly; the owner or the resume
    /// policy explicitly decided, with this command, that it may be
    /// recovered.
    Recover(Decision),
}

/// What became of one delivered owner answer.
#[derive(Debug, Clone, PartialEq, Eq)]
enum InputVerdict {
    /// Not now: a pass runs, or there is no execution yet. The control
    /// plane delivers it again.
    Later,
    /// The Engine has it: just now (`first`), or from an earlier delivery
    /// whose acknowledgement was lost.
    Taken {
        /// Whether this delivery is the one that handed it over.
        first: bool,
    },
    /// The Engine refused it, for this reason.
    Refused(String),
}

/// The command that authorized recovering a storage after an unclean stop,
/// and who issued it.
#[derive(Debug, Clone, Copy)]
struct Decision {
    command: OwnerCommand,
    actor: CommandActor,
}

/// The mark in storage that says the comment of `message` was taken.
fn resume_message_mark(message: &ResumeMessage) -> String {
    format!("resume-message:{}", message.key)
}

/// The key of `message` when the storage says it gave it. A mark that cannot
/// be read counts as not given: the comment is then sent again, never lost.
fn taken_key(message: &ResumeMessage, consumed: Result<bool, RunnerError>) -> Option<String> {
    let taken = consumed.unwrap_or_else(|error| {
        tracing::warn!(%error, "the mark of the comment on the pause cannot be read");
        false
    });
    taken.then(|| message.key.clone())
}

impl Decision {
    /// What the recovered action's history says about who decided.
    fn comment(self) -> String {
        match (self.actor, self.command) {
            (CommandActor::Policy, _) => "resumed automatically after workload loss".to_string(),
            (CommandActor::Owner, OwnerCommand::Start) => {
                "owner start after the task's workload stopped unexpectedly".to_string()
            }
            (CommandActor::Owner, _) => {
                "owner resume after the task's workload stopped unexpectedly".to_string()
            }
        }
    }
}

impl Session {
    /// What sends the next usage report: the injected sender, else the
    /// link's client, when there is one.
    fn usage_sender(&mut self) -> Option<Arc<dyn usage::UsageSender>> {
        if let Some(sender) = &self.usage_sender {
            return Some(Arc::clone(sender));
        }
        self.link
            .client()
            .map(|client| Arc::new(client) as Arc<dyn usage::UsageSender>)
    }

    /// Decides how to continue, starts the work and drives it.
    async fn begin(&mut self, spec: &TaskLaunchSpec) -> Result<RunnerExit, RunnerError> {
        self.operations
            .listen(self.storage.root(), &self.storage.bookkeeping_dir());
        if let Some(exit) = self.start_work(spec).await? {
            return Ok(exit);
        }
        self.drive().await
    }

    /// Decides how to continue and starts the work, without the control
    /// loop. `Some` when the runner must stop instead (R13).
    async fn start_work(
        &mut self,
        spec: &TaskLaunchSpec,
    ) -> Result<Option<RunnerExit>, RunnerError> {
        let store = self.engine.store().clone();
        let mut executions = store.list_execution_ids()?;
        self.execution_id = match executions.len() {
            0 => None,
            1 => executions.pop(),
            _ => return Err(RunnerError::SeveralExecutions(executions.join(", "))),
        };

        let previous = self.storage.session()?;
        let continuation = match (&self.execution_id, &previous) {
            (None, _) => Continuation::Fresh,
            (Some(_), None) => Continuation::Clean,
            (Some(_), Some(previous)) if previous.closed.is_some() => Continuation::Clean,
            (Some(_), Some(previous)) => match self.owner_decision(previous).await? {
                Some(decision) => Continuation::Recover(decision),
                None => return self.refuse_without_decision().await.map(Some),
            },
        };

        self.storage.write_session(&SessionRecord::open(
            &self.incarnation,
            self.link
                .launch
                .as_ref()
                .map(|launch| launch.launch_generation),
        ))?;
        // The file says "starting" and nothing stale from an earlier run.
        self.sync_runner_state(None);
        // A queued or paused task may have missed a change of the default:
        // its first action starts on the current one, not on the fallback.
        self.ask_default_harness().await?;

        match continuation {
            Continuation::Fresh => {
                let execution = self.engine.start(
                    &self.definition,
                    spec.inputs.clone(),
                    workspace(&self.storage, spec),
                )?;
                tracing::info!(execution_id = %execution.id, "started the task's execution");
                self.execution_id = Some(execution.id.clone());
                // No wait for the launch view here: a task that starts its
                // execution has no pause behind it, so no comment waits, and
                // a start must work offline.
                self.take_resume_message()?;
                self.resume_pass()?;
            }
            Continuation::Clean => {
                // The first poll may have failed: the comment of a pause is
                // known only once the launch view is. The wait is short: a
                // runner restarted while the control plane is away goes on
                // without the comment, which stays in the record.
                let _ =
                    tokio::time::timeout(self.timing.clean_launch_wait, self.await_launch()).await;
                match self.take_startup_moves().await? {
                    StartupMoves::None => self.go_on()?,
                    StartupMoves::Applied => {}
                    StartupMoves::Refused => return self.stop_after_refused_moves().await,
                }
            }
            Continuation::Recover(decision) => {
                if let Some(exit) = self.recover(decision).await? {
                    return Ok(Some(exit));
                }
            }
        }
        // After the runner's own recovery, like the daemon's startup hook.
        self.conductor.restore_at_startup();
        self.request_title();
        self.workspaces.refresh();
        self.starting = false;
        self.sync_runner_state(None);
        Ok(None)
    }

    /// Asks the conductor, once, to name a task whose operator typed no
    /// title, from the task's own text. The execution does not wait for it:
    /// a conductor that cannot run, or fails, leaves the title empty.
    fn request_title(&mut self) {
        if !self.title_wanted {
            return;
        }
        let Some(execution_id) = self.execution_id.clone() else {
            return;
        };
        let Ok(registry) = self.conductor.registry() else {
            // Asked again if the conductor becomes available.
            return;
        };
        let Ok(execution) = self.engine.store().load_execution(&execution_id) else {
            return;
        };
        let description = snapshot::task_description(&self.definition, &execution);
        match registry.request_title(&execution_id, &description) {
            Ok(true) => {
                self.title_wanted = false;
                tracing::info!("asked the conductor to name the task")
            }
            Ok(false) => self.title_wanted = false,
            Err(error) => {
                tracing::warn!(%error, "the conductor could not be asked to name the task")
            }
        }
    }

    /// The comment on the pause this launch ends, unless this storage took it
    /// before. The control plane drops it from the record once a poll says
    /// it was taken; the mark in storage covers the launches before that.
    fn untaken_resume_message(&self) -> Result<Option<ResumeMessage>, RunnerError> {
        let Some(message) = self
            .link
            .launch
            .as_ref()
            .and_then(|launch| launch.resume_message.clone())
        else {
            return Ok(None);
        };
        let taken = self
            .storage
            .input_consumed(&resume_message_mark(&message))?;
        Ok((!taken).then_some(message))
    }

    /// Gives the agent the comment the owner left on the pause this launch
    /// ends, before any work goes on. A comment that cannot be given stops
    /// the launch: the record keeps it for the next one.
    fn take_resume_message(&mut self) -> Result<(), RunnerError> {
        let Some(message) = self.untaken_resume_message()? else {
            return Ok(());
        };
        let Some(execution_id) = self.execution_id.clone() else {
            tracing::warn!("a comment on the pause waits, but the task has no execution yet");
            return Ok(());
        };
        self.engine
            .leave_resume_message(&execution_id, &message.key, &message.text)?;
        self.storage
            .record_consumed_input(&resume_message_mark(&message))
    }

    /// Asks the control plane once, without waiting, which default harness
    /// to follow, and applies it. Unreachable, the runner starts on the one
    /// it has.
    async fn ask_default_harness(&mut self) -> Result<(), RunnerError> {
        let Some(client) = self.link.client() else {
            return Ok(());
        };
        // Naming the request the execution waits on: a poll that names
        // another (or none) turns the owner's queued answers to it obsolete.
        let pending = self.pending_input_id()?;
        match client.poll_with(&self.poll_query(pending, 0)).await {
            // What else the answer carries — answers, commands, reads — is
            // offered again by the next poll until settled: drive picks it
            // up there. The commands are kept, so a step move the owner
            // queued is carried out before any pass starts.
            Ok(response) => {
                self.take_answer_header(response.default_harness, response.launch)?;
                self.link.expires_at = Some(response.credential_expires_at);
                self.startup_commands = response.commands;
            }
            Err(error) => self.link.failed(&error, &self.timing),
        }
        Ok(())
    }

    /// A poll naming the request waited on and the harness settled on:
    /// the one the runner runs on or, while it cannot switch, the default
    /// it cannot run — so the control plane answers at once only a default
    /// the runner has not applied yet, never one it already turned down.
    fn poll_query(&self, pending_input_id: Option<String>, wait_secs: u64) -> RunnerPollQuery {
        let harness = match &self.harness_unavailable {
            Some(unavailable) => unavailable.harness.clone(),
            None => self.harness.get(),
        };
        RunnerPollQuery {
            pending_input_id,
            wait_secs: Some(wait_secs),
            defer_materials: false,
            harness: Some(harness),
            resume_message_taken: self.taken_resume_message_key(),
        }
    }

    /// The key of the comment on the pause the launch view still carries and
    /// this storage already gave to the agent: saying so lets the control
    /// plane drop it. Said on every poll until it is dropped, so a lost
    /// answer costs nothing.
    fn taken_resume_message_key(&self) -> Option<String> {
        let message = self.link.launch.as_ref()?.resume_message.as_ref()?;
        taken_key(
            message,
            self.storage.input_consumed(&resume_message_mark(message)),
        )
    }

    /// Applies what every answer of the control plane carries, in one
    /// order: the link worked, then the default harness — an action the
    /// rest of the answer resumes starts on it — then the launch.
    fn take_answer_header(
        &mut self,
        default_harness: Option<TaskDefaultHarness>,
        launch: RunnerLaunchView,
    ) -> Result<(), RunnerError> {
        self.link.succeeded();
        self.follow_default_harness(default_harness);
        self.learn_launch(launch)
    }

    /// Applies what the control plane says of the installation's default
    /// harness (see the module documentation): switches to it when this
    /// environment can run it, otherwise keeps the live harness and says
    /// why. `None` changes nothing.
    fn follow_default_harness(&mut self, default: Option<TaskDefaultHarness>) {
        let Some(default) = default else {
            return;
        };
        let current = self.harness.get();
        let unavailable = match default {
            TaskDefaultHarness::Available { harness } if harness == current => None,
            TaskDefaultHarness::Available { harness } => {
                match self.conductor.probe().unavailable(&harness) {
                    None => {
                        self.switch_harness(&current, harness);
                        None
                    }
                    Some(reason) => Some((harness, reason)),
                }
            }
            TaskDefaultHarness::Unavailable { harness, reason } => Some((harness, reason)),
        }
        .map(|(harness, reason)| HarnessUnavailable {
            harness,
            kept: current,
            reason,
        });
        if unavailable != self.harness_unavailable {
            if let Some(unavailable) = &unavailable {
                tracing::info!(
                    harness = %unavailable.harness,
                    kept = %unavailable.kept,
                    reason = %unavailable.reason,
                    "the default harness cannot run for this task; keeping the current one"
                );
            }
            self.harness_unavailable = unavailable;
            self.report_forced = true;
        }
    }

    /// Moves the agent actions to come and the conductor from `current`
    /// to `harness`, which can run here. Work does not stop over it: only
    /// a later incarnation would start on the older harness.
    fn switch_harness(&mut self, current: &str, harness: String) {
        tracing::info!(from = %current, to = %harness, "following the default harness");
        if let Err(error) = self.storage.record_applied_harness(&harness) {
            tracing::warn!(%error, "the harness switched to cannot be recorded");
        }
        self.harness.set(harness);
        self.conductor.refresh(None);
        self.request_title();
    }

    /// Waits until the control plane has said how this incarnation was
    /// launched, and returns what it said.
    async fn await_launch(&mut self) -> RunnerLaunchView {
        loop {
            if let Some(launch) = &self.link.launch {
                return launch.clone();
            }
            if let Some(client) = self.link.client() {
                match client.poll_with(&self.poll_query(None, 0)).await {
                    Ok(response) => {
                        self.link.succeeded();
                        self.link.launch = Some(response.launch.clone());
                        self.startup_commands = response.commands;
                        continue;
                    }
                    Err(error) => self.link.failed(&error, &self.timing),
                }
            } else {
                self.link.failed(&ClientError::Unauthorized, &self.timing);
            }
            tokio::time::sleep_until(self.link.next_attempt).await;
        }
    }

    /// Waits for the control plane to say which command launched this
    /// incarnation, and returns it when it authorizes recovering the
    /// storage `previous` left behind.
    async fn owner_decision(
        &mut self,
        previous: &SessionRecord,
    ) -> Result<Option<Decision>, RunnerError> {
        tracing::warn!(
            previous = %previous.incarnation,
            "the previous runner stopped unexpectedly; waiting for the owner's decision"
        );
        let launch = self.await_launch().await;

        if previous.incarnation == self.incarnation {
            // The same incarnation started again: nobody decided anything.
            return Ok(None);
        }
        let Some(command) = launch.authorized_by else {
            return Ok(None);
        };
        // A decision taken before the loss would be at the lost runner's
        // own generation or older; only a newer one answers this loss.
        if previous
            .launch_generation
            .is_some_and(|lost| launch.launch_generation <= lost)
        {
            return Ok(None);
        }
        Ok(Some(Decision {
            command,
            actor: launch.authorized_by_actor.unwrap_or_default(),
        }))
    }

    /// Reports that the storage waits for a start/resume (the owner's or the
    /// resume policy's) and stops, having changed nothing.
    async fn refuse_without_decision(&mut self) -> Result<RunnerExit, RunnerError> {
        let problem = RunnerProblem {
            code: PROBLEM_OWNER_DECISION.to_string(),
            message: "the previous runner of this task stopped unexpectedly; it is recovered \
                      only after the owner explicitly starts or resumes the task"
                .to_string(),
        };
        let mut snapshot = self.snapshot(Some(problem.clone()), true)?;
        snapshot.snapshot_sequence = self.storage.next_snapshot_sequence()?;
        send_until(&mut self.link, &self.timing, &snapshot).await;
        Ok(RunnerExit::Problem(problem))
    }

    /// Runs reconciliation the owner or the resume policy authorized and,
    /// when it finds an action that was in flight (or an execution an earlier
    /// attempt already left `Unknown`), starts that action again.
    ///
    /// `Some` when a step move queued for the launch was refused: the
    /// session closed at the safe point and the runner must stop.
    async fn recover(&mut self, decision: Decision) -> Result<Option<RunnerExit>, RunnerError> {
        let execution_id = self.execution_id.clone().unwrap_or_default();
        let reconciliation = reconcile(self.engine.store(), &execution_id)?;
        tracing::info!(?decision, outcome = ?reconciliation.outcome, "recovering after an unexpected stop");
        // A step the owner chose replaces the recovery of the one in flight.
        match self.take_startup_moves().await? {
            StartupMoves::None => {}
            StartupMoves::Applied => return Ok(None),
            StartupMoves::Refused => return self.stop_after_refused_moves().await,
        }
        // An execution an earlier attempt already turned `Unknown` is not
        // examined again, but it is still waiting for this explicit recovery,
        // and it takes no comment on its own.
        let needs_recovery = matches!(
            reconciliation.outcome,
            ReconciliationOutcome::InterruptedAction { .. }
                | ReconciliationOutcome::NotApplicable {
                    status: ExecutionStatus::Unknown
                }
        );
        if needs_recovery {
            // The owner's comment rides on the recovery: it continues the
            // step's session with it, or puts it in the note.
            let message = self.untaken_resume_message()?;
            self.recover_with_message(&execution_id, Some(decision.comment()), message)?;
            return Ok(None);
        }
        self.go_on()?;
        Ok(None)
    }

    /// Carries out the step moves the owner queued for this launch — a
    /// chosen step, a transition — before any pass starts, so the step the
    /// task stopped at does not run first. Whether there were any.
    ///
    /// The control plane is not told here: the next poll delivers them
    /// again, and the verdict recorded now answers it. When one is refused,
    /// no step starts and the caller closes the session at the safe point:
    /// the owner reads why and decides again. Every move is settled first;
    /// one that applied stays applied, and the comment is not taken.
    ///
    /// Commands with a record (Done or Begun) are only acknowledged: they
    /// are no move of this launch, take no comment and never refuse it.
    /// With no unseen move the launch goes on as if none was queued.
    ///
    /// The comment left on the pause goes to the last unseen move only, so a move
    /// that a later one replaces cannot take it away.
    async fn take_startup_moves(&mut self) -> Result<StartupMoves, RunnerError> {
        let moves: Vec<DeliveredOperatorCommand> = std::mem::take(&mut self.startup_commands)
            .into_iter()
            .filter(|delivered| {
                matches!(
                    delivered.command,
                    narsor_protocol::controller::OperatorCommand::SelectStep { .. }
                        | narsor_protocol::controller::OperatorCommand::Transition { .. }
                )
            })
            .collect();
        if moves.is_empty() {
            return Ok(StartupMoves::None);
        }
        // A command this storage has a record of was carried out (or
        // rejected) by an earlier launch: it is only acknowledged, and is
        // no move of this launch.
        let mut recorded = Vec::with_capacity(moves.len());
        for delivered in &moves {
            recorded.push(!matches!(
                self.storage.command_progress(&delivered.command_id)?,
                storage::CommandProgress::Unseen
            ));
        }
        let last_unseen = recorded.iter().rposition(|recorded| !recorded);
        let mut refused = false;
        for (index, delivered) in moves.into_iter().enumerate() {
            let is_recorded = recorded[index];
            self.launching = !is_recorded;
            self.launch_comment_wanted = Some(index) == last_unseen;
            let id = delivered.command_id.clone();
            let verdict = self.settle_command(delivered).await?;
            refused |= !is_recorded && !verdict.applied;
            // A refusal ends the launch, so its reason goes to the owner
            // now: no poll follows to deliver it.
            if let Some(client) = self.link.client() {
                if let Err(error) = client
                    .ack_command(&id, verdict.applied, verdict.detail)
                    .await
                {
                    // Redelivered later and answered from the recorded verdict.
                    self.link.failed(&error, &self.timing);
                }
            }
        }
        self.launching = false;
        self.launch_comment_wanted = false;
        if last_unseen.is_none() {
            return Ok(StartupMoves::None);
        }
        if refused {
            tracing::warn!("a step move queued for this launch was refused; no step starts");
            return Ok(StartupMoves::Refused);
        }
        let execution_id = self.execution_id.clone().unwrap_or_default();
        let status = self.engine.store().load_execution(&execution_id)?.status;
        if matches!(status, ExecutionStatus::Running | ExecutionStatus::Paused) {
            // Given with the chosen step's own comment already, or — for a
            // step that runs no agent — as the comment of the work that
            // goes on.
            self.take_resume_message()?;
        }
        self.resume_pass()?;
        Ok(StartupMoves::Applied)
    }

    /// Ends the launch after a refused step move: the session closes, so
    /// the task is stopped again and the owner decides anew. With the
    /// control plane in reach, the stop is reported as a problem: at launch
    /// the task is running, so it would not accept a safe point.
    async fn stop_after_refused_moves(&mut self) -> Result<Option<RunnerExit>, RunnerError> {
        self.close_session("a step move queued for the launch was refused")?;
        if self.link.client().is_none() {
            return Ok(Some(RunnerExit::Stopped { clean: true }));
        }
        let problem = RunnerProblem {
            code: PROBLEM_OWNER_DECISION.to_string(),
            message: "a step move queued for the launch was refused; the task is stopped \
                      until the owner decides anew"
                .to_string(),
        };
        let mut snapshot = self.snapshot(Some(problem.clone()), true)?;
        snapshot.snapshot_sequence = self.storage.next_snapshot_sequence()?;
        send_until(&mut self.link, &self.timing, &snapshot).await;
        Ok(Some(RunnerExit::Problem(problem)))
    }

    /// Goes on after a stop with nothing to reconcile. A step that failed
    /// and the owner wrote to since is recovered with the comment, in the
    /// session it failed in when there is one; a running or paused execution
    /// gets the comment for the work that goes on. A step cut mid-pass by a
    /// stop (`Unknown`) is recovered, with the comment when there is one, as
    /// a recovery after a loss is: the owner's resume is the decision it
    /// waits for. Any other execution (one that waits for an event or has
    /// ended) cannot take it: the comment stays stored and the launch goes
    /// on without it.
    fn go_on(&mut self) -> Result<(), RunnerError> {
        let Some(execution_id) = self.execution_id.clone() else {
            self.take_resume_message()?;
            return self.resume_pass();
        };
        let status = self.engine.store().load_execution(&execution_id)?.status;
        match status {
            ExecutionStatus::Failed => {
                if let Some(message) = self.untaken_resume_message()? {
                    return self.recover_with_message(&execution_id, None, Some(message));
                }
            }
            ExecutionStatus::Running | ExecutionStatus::Paused => self.take_resume_message()?,
            ExecutionStatus::Unknown => {
                let message = self.untaken_resume_message()?;
                return self.recover_with_message(
                    &execution_id,
                    Some(RESUME_OF_A_CUT_STEP.to_string()),
                    message,
                );
            }
            _ => {
                if self.untaken_resume_message()?.is_some() {
                    tracing::warn!(
                        ?status,
                        "a comment to the agent waits, but the execution cannot take it"
                    );
                }
            }
        }
        self.resume_pass()
    }

    /// Recovers the execution with the runner's `comment` and the owner's
    /// `message`, and starts its pass.
    fn recover_with_message(
        &mut self,
        execution_id: &str,
        comment: Option<String>,
        message: Option<ResumeMessage>,
    ) -> Result<(), RunnerError> {
        let recovery = Recovery {
            comment,
            owner_message: message.as_ref().map(|message| OwnerMessage {
                key: message.key.clone(),
                text: message.text.clone(),
            }),
            ..Recovery::default()
        };
        let handle = self.engine.try_begin_recover_with(execution_id, recovery)?;
        // The execution holds the comment already, under its key: a mark
        // that cannot be written risks no second delivery, a failed launch
        // would lose it.
        if let Some(message) = message {
            if let Err(error) = self
                .storage
                .record_consumed_input(&resume_message_mark(&message))
            {
                tracing::warn!(%error, "the comment to the agent cannot be marked as given");
            }
        }
        self.spawn_pass(handle);
        Ok(())
    }

    /// Starts a pass for a runnable execution; leaves one that waits for
    /// input or has ended alone.
    fn resume_pass(&mut self) -> Result<(), RunnerError> {
        let Some(execution_id) = self.execution_id.clone() else {
            return Ok(());
        };
        let status = self.engine.store().load_execution(&execution_id)?.status;
        if matches!(status, ExecutionStatus::Running | ExecutionStatus::Paused) {
            let handle = self.engine.try_begin_resume(&execution_id)?;
            self.spawn_pass(handle);
        }
        Ok(())
    }

    fn spawn_pass(&mut self, handle: crate::engine::RunHandle) {
        let definition = Arc::clone(&self.definition);
        self.pass = Some(tokio::spawn(async move {
            handle.run_to_completion(&definition).await
        }));
    }

    /// Whether a pass is driving the execution: the runner's own, or one
    /// the conductor started.
    fn pass_active(&self) -> bool {
        self.pass.as_ref().is_some_and(|pass| !pass.is_finished())
            || self.conductor.passes().active()
    }

    fn snapshot(
        &mut self,
        problem: Option<RunnerProblem>,
        stopping: bool,
    ) -> Result<RunnerSnapshot, RunnerError> {
        let state = self.sync_runner_state(problem);
        snapshot::build(
            &self.engine,
            &mut self.cache,
            snapshot::SnapshotContext {
                workspaces: &self.workspaces,
                execution_id: self.execution_id.as_deref(),
                state: &state,
                stopping,
                conductor_unavailable: self.conductor.unavailable_reason(),
            },
        )
    }

    /// The control loop: reports, polls, delivers, until told to stop.
    async fn drive(&mut self) -> Result<RunnerExit, RunnerError> {
        let mut events = self.engine.subscribe();
        let readings_changed = Arc::clone(&self.readings_changed);
        let mut dirty = true;
        let mut last_report: Option<Instant> = None;
        let mut poll: Option<InFlightPoll> = None;
        let mut pause_asked = false;

        loop {
            // Before a pause or stop is honoured: what the last pass left
            // for the owner goes out while this workload still exists.
            if self.outbox_due && !self.pass_active() && self.link.ready() {
                self.publish_outbox().await;
            }
            match self.directive {
                RunnerDirective::PauseAtSafePoint => {
                    if self.pass_active() {
                        if !pause_asked {
                            if let Some(execution_id) = &self.execution_id {
                                tracing::info!(
                                    "pause requested; stopping at the next step boundary"
                                );
                                self.engine.pause(execution_id);
                            }
                            pause_asked = true;
                        }
                    } else {
                        abort_poll(&mut poll);
                        if let Some(exit) = self.finish_at_safe_point().await? {
                            return Ok(exit);
                        }
                    }
                }
                RunnerDirective::Stop => {
                    abort_poll(&mut poll);
                    return self.stop();
                }
                RunnerDirective::Continue => pause_asked = false,
            }

            // The file follows the state the loop just acted on.
            self.sync_runner_state(None);

            // Before the report: a refused one would otherwise hold the
            // link back each time, and the renewal it needs never be made.
            if self.link.renew_due(self.timing.renew_margin) && self.link.ready() {
                self.renew().await;
            }

            let now = Instant::now();
            let report_due = last_report.is_none_or(|at| {
                (dirty && now >= at + self.timing.report_interval)
                    || now >= at + self.timing.heartbeat
            });
            if report_due && self.link.ready() {
                if self.report().await? {
                    dirty = false;
                }
                last_report = Some(Instant::now());
            }
            if std::mem::take(&mut self.report_forced) {
                dirty = true;
            }

            let pending = self.pending_input_id()?;
            let asked = pending.clone();
            if poll.as_ref().is_some_and(|poll| poll.asked != asked) {
                // Asked for another request than the one waited on now: an
                // answer to the new one must not wait out the old
                // long-poll.
                abort_poll(&mut poll);
            }
            if poll.is_none() && self.link.ready() {
                if let Some(client) = self.link.client() {
                    let query = RunnerPollQuery {
                        defer_materials: self.materials_deferred(),
                        ..self.poll_query(pending.clone(), self.timing.poll_wait.as_secs())
                    };
                    poll = Some(InFlightPoll {
                        asked,
                        handle: tokio::spawn(async move { client.poll_with(&query).await }),
                    });
                }
            }

            let wake = self.next_wake(last_report, dirty);
            tokio::select! {
                finished = wait_for(&mut self.pass) => {
                    self.pass = None;
                    self.attempt = None;
                    self.workspaces.refresh();
                    dirty = true;
                    self.outbox_due = true;
                    match finished {
                        Ok(Ok(execution)) => tracing::info!(status = ?execution.status, "the engine pass stopped"),
                        Ok(Err(error)) => tracing::warn!(%error, "the engine pass ended with an error"),
                        Err(error) if error.is_cancelled() => tracing::info!("the engine pass was stopped"),
                        Err(error) => tracing::error!(%error, "the engine pass panicked"),
                    }
                }
                Some(call) = self.operations.calls.recv() => {
                    self.handle_operation(call);
                    dirty = true;
                }
                _ = self.conductor.passes().ended() => {
                    self.attempt = None;
                    dirty = true;
                    self.outbox_due = true;
                }
                answered = wait_for_poll(&mut poll) => {
                    poll = None;
                    match answered {
                        Ok(Ok(response)) => {
                            self.absorb(response).await?;
                            dirty = true;
                        }
                        Ok(Err(error)) => self.link.failed(&error, &self.timing),
                        Err(_) => {}
                    }
                }
                event = events.recv() => {
                    if let Ok(event) = &event {
                        self.follow_attempt(&event.data);
                    }
                    if matches!(&event, Ok(event) if matches!(event.data, EventData::TransitionTaken { .. })) {
                        self.workspaces.refresh();
                    }
                    if !matches!(event, Err(broadcast::error::RecvError::Closed)) {
                        dirty = true;
                    }
                }
                () = readings_changed.notified() => {
                    dirty = true;
                }
                // Only once a report waits and no other is on its way.
                () = self.usage.ready() => {
                    let sender = self.usage_sender();
                    self.usage.forward(sender);
                }
                _ = tokio::time::sleep_until(wake) => {}
            }
        }
    }

    /// When the loop must look again even if nothing happens.
    fn next_wake(&self, last_report: Option<Instant>, dirty: bool) -> Instant {
        let now = Instant::now();
        let mut wake = now + self.timing.heartbeat;
        if let Some(at) = last_report {
            wake = wake.min(at + self.timing.heartbeat);
            if dirty {
                wake = wake.min(at + self.timing.report_interval);
            }
        }
        if !self.link.ready() {
            wake = wake.min(self.link.next_attempt);
        } else {
            // A poll could not be started (unreadable credential): retry.
            wake = wake.min(now + self.timing.retry_min);
        }
        wake.max(now + Duration::from_millis(10))
    }

    /// The request the execution waits on, while no pass runs.
    fn pending_input_id(&self) -> Result<Option<String>, RunnerError> {
        if self.pass_active() {
            return Ok(None);
        }
        let Some(execution_id) = &self.execution_id else {
            return Ok(None);
        };
        Ok(self
            .engine
            .pending_input(execution_id)?
            .map(|pending| pending.episode_key().to_string()))
    }

    /// Sends a fresh snapshot; true when the control plane took it.
    async fn report(&mut self) -> Result<bool, RunnerError> {
        let Some(client) = self.link.client() else {
            self.link.failed(&ClientError::Unauthorized, &self.timing);
            return Ok(false);
        };
        let mut snapshot = self.snapshot(None, false)?;
        snapshot.snapshot_sequence = self.storage.next_snapshot_sequence()?;
        match send_snapshot(&client, &snapshot).await {
            Ok(response) => {
                self.take_answer_header(response.default_harness, response.launch)?;
                self.directive = response.directive;
                self.storage.record_reported_cursor(snapshot.event_cursor)?;
                Ok(true)
            }
            Err(error) => {
                self.link.failed(&error, &self.timing);
                Ok(false)
            }
        }
    }

    /// Records the launch generation in the open session once it is known.
    fn learn_launch(&mut self, launch: RunnerLaunchView) -> Result<(), RunnerError> {
        if let Some(mut session) = self.storage.session()? {
            if session.incarnation == self.incarnation
                && session.closed.is_none()
                && session.launch_generation.is_none()
            {
                session.launch_generation = Some(launch.launch_generation);
                self.storage.write_session(&session)?;
            }
        }
        self.link.launch = Some(launch);
        Ok(())
    }

    async fn renew(&mut self) {
        self.link.renew(&self.timing).await;
    }

    /// Acts on a poll answer: the default harness first — an action the
    /// same answer's input resumes starts on it — then directive, input,
    /// operator commands, page requests.
    async fn absorb(&mut self, response: RunnerPollResponse) -> Result<(), RunnerError> {
        self.take_answer_header(response.default_harness, response.launch)?;
        self.link.expires_at = Some(response.credential_expires_at);
        self.directive = response.directive;
        for input in response.inputs {
            self.deliver(input).await?;
        }
        for command in response.commands {
            self.carry_out(command).await?;
        }
        for request in response.conversation_pages {
            self.serve_page(request).await;
        }
        for request in response.execution_events {
            self.serve_events(request).await;
        }
        for request in response.conductor_reads {
            self.serve_conductor_read(request).await;
        }
        for request in response.execution_details {
            self.serve_details(request).await;
        }
        for request in response.execution_states {
            self.serve_state(request).await;
        }
        if !response.materials.is_empty() && !self.materials_deferred() {
            self.receive_materials(response.materials).await;
        }
        Ok(())
    }

    /// Hands one owner answer to the Engine, at most once.
    async fn deliver(&mut self, input: DeliveredInput) -> Result<(), RunnerError> {
        let Some(client) = self.link.client() else {
            return Ok(());
        };
        let input_id = input.input_id.clone();
        match self.take_input(input)? {
            InputVerdict::Later => {}
            InputVerdict::Taken { first: false } => {
                // Our acknowledgement was lost; the Engine has it already.
                let _ = client.ack_input(&input_id, true, None).await;
            }
            InputVerdict::Taken { first: true } => {
                if let Err(error) = client.ack_input(&input_id, true, None).await {
                    // Redelivered later and answered from the consumed record.
                    self.link.failed(&error, &self.timing);
                }
            }
            InputVerdict::Refused(reason) => {
                if let Err(error) = client.ack_input(&input_id, false, Some(reason)).await {
                    self.link.failed(&error, &self.timing);
                }
            }
        }
        Ok(())
    }

    /// Hands one owner answer to the Engine, unless this storage took it
    /// before, and starts the pass it resumes.
    fn take_input(&mut self, input: DeliveredInput) -> Result<InputVerdict, RunnerError> {
        if self.storage.input_consumed(&input.input_id)? {
            return Ok(InputVerdict::Taken { first: false });
        }
        if self.pass_active() {
            // Redelivered on a later poll, once nothing runs.
            return Ok(InputVerdict::Later);
        }
        let Some(execution_id) = self.execution_id.clone() else {
            return Ok(InputVerdict::Later);
        };
        let permission_decision = input.delivery.permission_decision.map(|decision| {
            narsor_exec::engine::PermissionDecision {
                denial_index: decision.denial_index,
                decision: match decision.decision {
                    narsor_protocol::api::PermissionDecisionKindDto::Deny => {
                        narsor_exec::engine::PermissionDecisionKind::Deny
                    }
                    narsor_protocol::api::PermissionDecisionKindDto::Allow => {
                        narsor_exec::engine::PermissionDecisionKind::Allow
                    }
                },
                scope: decision.scope.map(|scope| match scope {
                    narsor_protocol::api::PermissionGrantScopeDto::ExactOperation => {
                        narsor_exec::engine::PermissionGrantScope::ExactOperation
                    }
                    narsor_protocol::api::PermissionGrantScopeDto::CommandGroup => {
                        narsor_exec::engine::PermissionGrantScope::CommandGroup
                    }
                    narsor_protocol::api::PermissionGrantScopeDto::Pattern => {
                        narsor_exec::engine::PermissionGrantScope::Pattern
                    }
                }),
                pattern: decision.pattern,
                message: decision.message,
            }
        });
        let episode = input.delivery.episode.clone();
        let delivery = HumanInputDelivery {
            values: input.delivery.values,
            chosen_label: input.delivery.chosen_label,
            artifacts: input.delivery.artifacts,
            variables: input.delivery.variables,
            comment: input.delivery.comment,
            agent_message: input.delivery.agent_message,
            action: input.delivery.action,
            episode: input.delivery.episode,
            permission_decision: permission_decision.clone(),
            // The control plane names the observer whose script answered
            // (R15); any other answer is a person's.
            answered_by: if input.observer.is_some() {
                AnsweredBy::Observer
            } else {
                AnsweredBy::Operator
            },
            observer: input.observer,
        };
        let started = if let Some(decision) = permission_decision {
            episode
                .as_deref()
                .ok_or_else(|| {
                    RunnerError::LaunchSpec("permission decision has no request id".into())
                })
                .and_then(|episode| {
                    self.engine
                        .try_begin_resolve_permission(
                            &self.definition,
                            &execution_id,
                            decision,
                            episode,
                        )
                        .map_err(RunnerError::from)
                })
        } else {
            self.engine
                .try_begin_deliver_human_input(&self.definition, &execution_id, &delivery)
                .map_err(RunnerError::from)
        };
        Ok(match started {
            Ok(handle) => {
                self.storage.record_consumed_input(&input.input_id)?;
                self.spawn_pass(handle);
                InputVerdict::Taken { first: true }
            }
            Err(RunnerError::Engine(EngineError::AlreadyRunning { .. })) => InputVerdict::Later,
            Err(error) => InputVerdict::Refused(error.to_string()),
        })
    }

    /// Uploads one bounded conversation page an owner waits for.
    async fn serve_page(&mut self, request: ConversationPageRequest) {
        let Some(execution_id) = self.execution_id.clone() else {
            return;
        };
        reader::serve_page(
            &mut self.link,
            &self.timing,
            self.engine.store(),
            &execution_id,
            request,
        )
        .await;
    }

    /// Uploads the details of the execution an owner waits for.
    async fn serve_details(&mut self, request: ExecutionDetailsRequest) {
        let Some(execution_id) = self.execution_id.clone() else {
            return;
        };
        reader::serve_details(
            &mut self.link,
            &self.timing,
            self.engine.store(),
            &execution_id,
            request,
        )
        .await;
    }

    /// Uploads the complete state of the execution an owner waits for. A
    /// runner without an execution yet says so, so its owner is answered now.
    async fn serve_state(&mut self, request: ExecutionStateRequest) {
        let Some(execution_id) = self.execution_id.clone() else {
            reader::fail_read(
                &mut self.link,
                &self.timing,
                &request.request_id,
                "the task has no execution yet",
            )
            .await;
            return;
        };
        reader::serve_state(
            &mut self.link,
            &self.timing,
            self.engine.store(),
            &execution_id,
            request,
        )
        .await;
    }

    /// Uploads the execution's events an owner waits for: those after the
    /// requested sequence, at most the requested number.
    async fn serve_events(&mut self, request: ExecutionEventsRequest) {
        let Some(execution_id) = self.execution_id.clone() else {
            return;
        };
        reader::serve_events(
            &mut self.link,
            &self.timing,
            self.engine.store(),
            &execution_id,
            request,
        )
        .await;
    }

    /// Closes the session cleanly, then reports the safe point a pause
    /// waits for until the control plane takes it. `None` when the task
    /// left the pause meanwhile and work goes on (the session is reopened).
    ///
    /// Closing comes first: the moment the control plane accepts the safe
    /// point, the controller may remove the compute, and the next
    /// incarnation must then find a clean stop, not an unexpected one.
    async fn finish_at_safe_point(&mut self) -> Result<Option<RunnerExit>, RunnerError> {
        self.close_session("paused at a safe point")?;
        loop {
            if self.link.ready() {
                if let Some(client) = self.link.client() {
                    let mut snapshot = self.snapshot(None, true)?;
                    snapshot.snapshot_sequence = self.storage.next_snapshot_sequence()?;
                    match send_snapshot(&client, &snapshot).await {
                        Ok(response) => {
                            self.take_answer_header(response.default_harness, response.launch)?;
                            self.storage.record_reported_cursor(snapshot.event_cursor)?;
                            self.directive = response.directive;
                            match response.directive {
                                RunnerDirective::PauseAtSafePoint | RunnerDirective::Stop => {
                                    tracing::info!("safe point acknowledged; stopping");
                                    return Ok(Some(RunnerExit::PausedAtSafePoint));
                                }
                                RunnerDirective::Continue => {
                                    self.reopen_session()?;
                                    return Ok(None);
                                }
                            }
                        }
                        Err(error) => self.link.failed(&error, &self.timing),
                    }
                } else {
                    self.link.failed(&ClientError::Unauthorized, &self.timing);
                }
            }
            tokio::time::sleep_until(self.link.next_attempt).await;
        }
    }

    /// Stops on the control plane's word.
    fn stop(&mut self) -> Result<RunnerExit, RunnerError> {
        if self.pass_active() {
            // Work is in flight and will be cut off with the workload: the
            // session stays open, so whoever comes next needs an owner
            // decision (archive deletes the storage anyway).
            tracing::warn!("told to stop while an engine pass runs");
            return Ok(RunnerExit::Stopped { clean: false });
        }
        self.close_session("stopped by the control plane")?;
        Ok(RunnerExit::Stopped { clean: true })
    }

    /// Marks the session open again after a pause that did not happen.
    fn reopen_session(&self) -> Result<(), RunnerError> {
        if let Some(mut session) = self.storage.session()? {
            session.closed = None;
            self.storage.write_session(&session)?;
        }
        Ok(())
    }

    fn close_session(&self, reason: &str) -> Result<(), RunnerError> {
        let mut session = self
            .storage
            .session()?
            .unwrap_or_else(|| SessionRecord::open(&self.incarnation, None));
        session.closed = Some(storage::SessionClose {
            at: Utc::now(),
            reason: reason.to_string(),
        });
        self.storage.write_session(&session)
    }
}

/// The Engine workspace of a task: every repository under `workspace/<name>`
/// (the cloned commit, or the copied folder), or the empty `workspace/`.
///
/// `path` is the primary repository itself, so a single-repository task works
/// where it always did; `root` is `workspace/` and `repositories` lists every
/// folder (see [`Workspace`]).
fn workspace(storage: &TaskStorage, spec: &TaskLaunchSpec) -> Workspace {
    let root = storage.workspace_dir().display().to_string();
    let mut entries = Vec::new();
    for (index, repository) in spec.workspace.repositories.iter().enumerate() {
        let dir = storage.repository_dir(&repository.name);
        let (info, base_commit) = match &repository.source {
            TaskRepositorySource::Local { .. } => (None, None),
            TaskRepositorySource::Git(identity) => {
                let name = identity
                    .repository
                    .clone()
                    .unwrap_or_else(|| crate::tasks::repository_name(&identity.remote_url));
                // A workspace pinned at admission is known only from its checkout.
                let commit = if identity.is_pinned() {
                    Some(identity.commit.clone())
                } else {
                    crate::workspace::checked_out_commit(&dir)
                };
                (
                    Some(RepositoryInfo {
                        id: name.clone(),
                        name,
                        provider: "git".to_string(),
                        remote: identity.remote_url.clone(),
                    }),
                    commit,
                )
            }
        };
        entries.push(WorkspaceRepository {
            name: repository.name.clone(),
            path: dir.display().to_string(),
            primary: index == 0,
            branch: repository.branch.clone(),
            repository: info,
            base_commit,
        });
    }

    let mut workspace = match entries.first() {
        None => Workspace::local_folder(root.clone()),
        Some(primary) => match primary.repository.clone() {
            Some(info) => {
                let mut workspace = Workspace::git_checkout(
                    primary.path.clone(),
                    info,
                    primary.base_commit.clone(),
                );
                workspace.base_commit = primary.base_commit.clone();
                workspace
            }
            None => Workspace::local_folder(primary.path.clone()),
        },
    };
    workspace.root = Some(root);
    workspace.repositories = entries;
    workspace
}

/// A long-poll under way, and the pending request it asked about.
struct InFlightPoll {
    /// The input request and the wait episode the poll named.
    asked: Option<String>,
    handle: JoinHandle<Result<RunnerPollResponse, ClientError>>,
}

fn abort_poll(poll: &mut Option<InFlightPoll>) {
    if let Some(poll) = poll.take() {
        poll.handle.abort();
    }
}

async fn wait_for<T>(handle: &mut Option<JoinHandle<T>>) -> Result<T, tokio::task::JoinError> {
    match handle {
        Some(handle) => handle.await,
        None => std::future::pending().await,
    }
}

async fn wait_for_poll(
    poll: &mut Option<InFlightPoll>,
) -> Result<Result<RunnerPollResponse, ClientError>, tokio::task::JoinError> {
    match poll {
        Some(poll) => (&mut poll.handle).await,
        None => std::future::pending().await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message() -> ResumeMessage {
        ResumeMessage {
            key: "c-1".to_string(),
            text: "mind the flaky test".to_string(),
        }
    }

    fn unreadable() -> RunnerError {
        RunnerError::Io {
            path: PathBuf::from("inputs.json"),
            source: std::io::Error::other("unreadable"),
        }
    }

    #[test]
    fn a_given_comment_is_said_taken() {
        assert_eq!(taken_key(&message(), Ok(true)), Some("c-1".to_string()));
        assert_eq!(taken_key(&message(), Ok(false)), None);
    }

    #[test]
    fn an_unreadable_mark_counts_as_not_given() {
        assert_eq!(taken_key(&message(), Err(unreadable())), None);
    }

    // The HOME and harness configuration a task's tools see.

    /// A task storage that deletes itself.
    struct Storage(TaskStorage);

    impl Storage {
        fn new() -> Self {
            let root = std::env::temp_dir().join(format!("narsor-home-{}", uuid::Uuid::new_v4()));
            let storage = TaskStorage::new(root);
            storage.prepare().unwrap();
            Self(storage)
        }
    }

    impl Drop for Storage {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(self.0.root());
        }
    }

    fn home(mode: HomeMode) -> HarnessHome {
        HarnessHome {
            mode,
            ..HarnessHome::default()
        }
    }

    fn variable<'a>(variables: &'a [(String, String)], name: &str) -> Option<&'a str> {
        variables
            .iter()
            .find(|(variable, _)| variable == name)
            .map(|(_, value)| value.as_str())
    }

    /// The default: HOME is the storage's own, no harness directory is
    /// set, and inherited API keys are dropped.
    #[test]
    fn the_private_home_is_the_storage_home_and_drops_inherited_api_keys() {
        let storage = Storage::new();
        let environment = MountedSecrets::new(None)
            .materialize(
                &crate::domain::ResolvedEnvironment::harness_only("codex"),
                Some(&storage.0.home_dir()),
            )
            .unwrap();
        let variables = harness_variables(&home(HomeMode::Private), &storage.0).unwrap();

        let home_dir = storage.0.home_dir().display().to_string();
        assert!(environment
            .variables()
            .any(|(name, value)| name == "HOME" && value == home_dir));
        assert!(variables.is_empty(), "{variables:?}");
        let removed: Vec<&str> = environment.removed().collect();
        assert!(removed.contains(&"ANTHROPIC_API_KEY") && removed.contains(&"OPENAI_API_KEY"));
    }

    /// A host HOME keeps the HOME the runner was started with and points the
    /// harnesses at the directories the backend configured.
    #[test]
    fn a_host_home_keeps_the_hosts_home_and_its_harness_directories() {
        let storage = Storage::new();
        let host = HarnessHome {
            mode: HomeMode::Host,
            codex_home: Some(PathBuf::from("/srv/codex")),
            claude_config_dir: Some(PathBuf::from("/srv/claude")),
            claude_profile_source: None,
        };
        let environment = MountedSecrets::new(None)
            .materialize(
                &crate::domain::ResolvedEnvironment::harness_only("codex"),
                None,
            )
            .unwrap();
        let variables = harness_variables(&host, &storage.0).unwrap();

        assert!(environment.variables().all(|(name, _)| name != "HOME"));
        assert_eq!(variable(&variables, "CODEX_HOME"), Some("/srv/codex"));
        assert_eq!(
            variable(&variables, "CLAUDE_CONFIG_DIR"),
            Some("/srv/claude")
        );
        assert!(environment
            .removed()
            .any(|name| name == "ANTHROPIC_API_KEY"));
    }

    /// A Claude profile source is merged into the work directory of the
    /// private HOME, and Claude is pointed at it.
    #[test]
    fn a_claude_profile_source_is_merged_into_the_private_work_directory() {
        let storage = Storage::new();
        let source = storage.0.root().join("profile-source");
        std::fs::create_dir_all(source.join("..data")).unwrap();
        std::fs::write(source.join("settings.json"), r#"{"model":"opus"}"#).unwrap();
        let profiled = HarnessHome {
            claude_profile_source: Some(source),
            ..home(HomeMode::Private)
        };

        let variables = harness_variables(&profiled, &storage.0).unwrap();

        let work = storage.0.home_dir().join(".claude");
        assert_eq!(
            variable(&variables, "CLAUDE_CONFIG_DIR"),
            Some(work.display().to_string().as_str())
        );
        assert!(work.join("settings.json").is_file());
    }

    /// A profile source that is the work directory itself (a local
    /// installation) is not copied, and Claude is pointed at it once.
    #[test]
    fn a_claude_profile_source_equal_to_the_work_directory_is_not_copied() {
        let storage = Storage::new();
        let claude = storage.0.root().join("claude");
        std::fs::create_dir_all(&claude).unwrap();
        std::fs::write(claude.join("settings.json"), "{}").unwrap();
        let local = HarnessHome {
            mode: HomeMode::Host,
            codex_home: None,
            claude_config_dir: Some(claude.clone()),
            claude_profile_source: Some(claude.clone()),
        };

        let variables = harness_variables(&local, &storage.0).unwrap();

        assert_eq!(
            variables,
            vec![(
                "CLAUDE_CONFIG_DIR".to_string(),
                claude.display().to_string()
            )]
        );
        assert!(!storage.0.home_dir().join(".claude").exists());
        assert!(!storage.0.claude_profile_base_dir().exists());
    }
}
