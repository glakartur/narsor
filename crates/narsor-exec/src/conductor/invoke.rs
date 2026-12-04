//! The harness-backed conductor: one invocation, from the snapshot to a
//! checked answer (U9).
//!
//! # Read-only, per harness (KTD5, R29)
//!
//! The conductor runs on the daemon's default harness, read from
//! [`DefaultHarnessSelector`](crate::persistence::DefaultHarnessSelector)
//! at every invocation, the same way an agent step picks it. A task runner has no selector: its conductor runs on the
//! default its control plane last handed it ([`LiveHarness`], U7) — the
//! harness its task was created with until then — read at every invocation
//! too. It never writes, and how that is enforced depends on the harness:
//!
//! * **claude-code, codex** enforce it themselves: the conductor runs in the
//!   task's workspace with read-only access, which the adapters turn into
//!   `--permission-mode plan` and `--sandbox read-only`;
//! * **opencode, github-copilot** (and any harness this list does not
//!   name) have no such mode, so the conductor runs in the scratch
//!   directory `tasks/{id}/conductor/scratch/` of the work tree, emptied at
//!   every invocation, and knows the task only from its snapshot — which
//!   then also carries the workflow's artifact files. There, read-only
//!   means isolation from the workspace, not a sandbox.
//!
//! A workspace that no longer exists is treated like the second case.
//!
//! # Context files
//!
//! The prompt carries the snapshot's core; the rest of the snapshot goes,
//! uncut, to context files in `tasks/{id}/conductor/scratch/context/`, for
//! both kinds of access ([`crate::conductor::snapshot`]). Every invocation
//! replaces them, and the harness makes them readable and lists them.
//!
//! # One try, no bookkeeping
//!
//! [`HarnessInvoker`] turns one [`Invocation`] into one outcome: it creates
//! no action attempt, emits no `ActionStarted` (the actor records
//! `ConductorStarted`/`Finished`, so D23 never sees an invocation) and
//! writes nothing to the execution. It never retries either — R24's one
//! repeat is the actor's, which counts every try durably before it runs
//! (see [`crate::conductor::actor`]). Every failure — the process, the
//! timeout, an answer without JSON, off the schema, or with a decision the
//! purpose does not allow — is an [`InvocationOutcome::Failed`], and never
//! a reason to invoke the conductor about the failure (R25).
//!
//! # Chat threads
//!
//! A chat reply continues the harness session its thread was last answered
//! in, on a harness that can (`RESUMABLE_HARNESSES`), and is shown only the
//! thread's entries the session may not hold (a gate's decision, a proposal
//! of a failure): those after the operator message the last answer replied
//! to, but the answers to it and to the messages before it. Every other run
//! starts fresh and is shown the thread's other entries instead. A resumed
//! run the harness refused — it failed before it opened a session, or said
//! it found no conversation — runs once more, fresh: the one run this
//! invoker repeats by itself, since an operator who sent a message gets an
//! answer rather than a lost session. The thread forgets its session only
//! when the harness said it found no conversation; a run that failed to
//! start may have failed for a passing reason. Any other failure (a time
//! limit, a usage limit, too many turns) is the answer, as a fresh run
//! would most likely fail the same way.
//!
//! # Chat mode
//!
//! An invoker built with [`HarnessInvoker::with_chat_mode`] runs
//! `ReplyToChat` as an interactive session instead (U7, see
//! [`crate::conductor::chat_mode`]): the first message of a thread opens a
//! session with an opening prompt, a later message of a live session is the
//! operator's text and nothing else, and the answer is plain text with no
//! JSON contract and no proposals. The conductor runs in its own writable
//! directory with the task's real files readable, and calls the runner's
//! operations through an MCP server. Every other purpose keeps the run
//! described above. An invoker without chat mode (a test's) answers chat in
//! the old way.
//!
//! # The time limit
//!
//! An invocation is bounded by the configured `agent_timeout`, the limit an
//! agent step without its own is given; with none configured, by
//! [`DEFAULT_CONDUCTOR_TIMEOUT`]. Unlike an agent step it is never
//! unbounded: the label rescue runs inline, under the pass's claim.

use std::collections::HashSet;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::conductor::actor::{ConductorAnswer, ConductorInvoker, Invocation, InvocationOutcome};
use crate::conductor::autopilot::Autopilot;
use crate::conductor::chat_mode::{
    self, ChatModeSetup, OpeningInput, PermissionRules, TurnGrant, DEFAULT_CHAT_TIMEOUT,
    NEW_SESSION_NOTICE,
};
use crate::conductor::prompt::{answer_schema, conductor_prompt_for, ConductorRepository};
use crate::conductor::response::ConductorResponse;
use crate::conductor::snapshot::{render, SnapshotInput};
use crate::conductor::store::{ChatAuthor, ChatEntry, ChatEntryKind, ConductorStore};
use crate::config::{agent_args_for, AgentArgs};
use crate::domain::{
    ChoiceDefinition, ConductorPurpose, WorkflowDefinition, WorkflowExecution, WorkspaceAccess,
};
use crate::engine::actions::agent::{DefaultHarnessSource, BUILT_IN_HARNESS};
use crate::engine::actions::answer::AnswerShape;
use crate::engine::actions::harness::request::empty_dir;
use crate::engine::actions::harness::{
    AgentRequest, AgentRunEnding, ContextFiles, HarnessRegistry, RunObservers, CLAUDE_CODE, CODEX,
};
use crate::engine::actions::session::{ConversationSink, ReadingTap};
use crate::engine::timeline_file::{task_conductor_key, ReadingSink, UsageReading};
use crate::persistence::{ExecutionStore, WorkPaths};

/// The time limit of an invocation when no `agent_timeout` is configured.
pub const DEFAULT_CONDUCTOR_TIMEOUT: Duration = Duration::from_secs(15 * 60);

/// The name of the context directory inside the scratch directory.
const CONTEXT_DIR: &str = "context";

/// The harnesses that enforce read-only access themselves (KTD5).
const SANDBOXED_HARNESSES: &[&str] = &[CLAUDE_CODE, CODEX];

/// The harnesses whose adapters continue an earlier session, so a chat
/// thread resumes the session of its last answer. The others answer every
/// message fresh, shown the thread's history.
const RESUMABLE_HARNESSES: &[&str] = &[CLAUDE_CODE];

/// How the conductor is kept from writing, for one invocation (KTD5).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConductorAccess {
    /// In the task's workspace, which the harness opens read-only.
    ReadOnlyWorkspace,
    /// In an empty scratch directory, knowing only the snapshot.
    Isolated,
}

impl ConductorAccess {
    /// The access the conductor gets on `harness`.
    pub fn for_harness(harness: &str) -> Self {
        if SANDBOXED_HARNESSES.contains(&harness) {
            Self::ReadOnlyWorkspace
        } else {
            Self::Isolated
        }
    }
}

/// The harness a conductor runs on, changeable while it works: the next
/// invocation reads it, the one under way is not touched.
#[derive(Debug)]
pub struct LiveHarness(Mutex<String>);

impl LiveHarness {
    /// A handle holding `harness`.
    pub fn new(harness: impl Into<String>) -> Self {
        Self(Mutex::new(harness.into()))
    }

    /// The harness the next invocation runs on.
    pub fn get(&self) -> String {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Chooses the harness of the invocations to come.
    pub fn set(&self, harness: impl Into<String>) {
        *self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = harness.into();
    }
}

/// The runner's live default is also what its agent actions that name no
/// harness start on (U7), read once per action like the daemon's selector.
impl DefaultHarnessSource for LiveHarness {
    fn current_harness(&self) -> String {
        self.get()
    }
}

/// The conductor, run on the default harness (U9).
#[derive(Debug, Clone)]
pub struct HarnessInvoker {
    profile: ConductorProfile,
    store: ExecutionStore,
    catalog_dir: PathBuf,
    work: WorkPaths,
    harnesses: HarnessRegistry,
    default_harness: Arc<dyn DefaultHarnessSource>,
    pinned_definition: Option<Arc<WorkflowDefinition>>,
    timeout: Duration,
    extra_args: AgentArgs,
    readings: Option<Arc<dyn ReadingSink>>,
    chat: Option<ChatModeSetup>,
}

/// The model tier and the effort the conductor runs with. Both come from the
/// daemon's configuration (`runner.conductor.model`, `runner.conductor.effort`); a field
/// that is not set leaves the choice to the harness.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ConductorProfile {
    /// One of [`crate::engine::step_profile::MODEL_TIERS`].
    pub model: Option<String>,
    /// One of [`crate::engine::step_profile::EFFORT_SCALE`].
    pub effort: Option<String>,
}

/// Hands what the conductor's harness run reports on to the sink, as the
/// use of the conductor and not of an agent.
#[derive(Debug)]
struct ConductorReadings(Arc<dyn ReadingSink>);

impl ReadingSink for ConductorReadings {
    fn record(&self, execution_id: &str, attempt_id: &str, reading: UsageReading) {
        self.0.record(
            execution_id,
            attempt_id,
            UsageReading::of_conductor(reading),
        );
    }
}

impl HarnessInvoker {
    /// An invoker over the executions of `store`, whose definitions are
    /// resolved against `catalog_dir` and whose scratch directories live in
    /// the work tree `work_dir`; the stock harnesses, the built-in default
    /// harness, the default limits.
    pub fn new(
        store: ExecutionStore,
        catalog_dir: impl Into<PathBuf>,
        work_dir: impl Into<PathBuf>,
    ) -> Self {
        Self {
            store,
            catalog_dir: catalog_dir.into(),
            work: WorkPaths::new(work_dir.into()),
            harnesses: HarnessRegistry::defaults(),
            default_harness: Arc::new(BUILT_IN_HARNESS.to_string()),
            pinned_definition: None,
            timeout: DEFAULT_CONDUCTOR_TIMEOUT,
            extra_args: AgentArgs::new(),
            profile: ConductorProfile::default(),
            readings: None,
            chat: None,
        }
    }

    /// Returns the invoker running the conductor on the model tier and the
    /// effort of `profile` (D10); an unset field is the harness's default.
    pub fn with_profile(mut self, profile: ConductorProfile) -> Self {
        self.profile = profile;
        self
    }

    /// Returns the invoker writing the tokens and cost of its runs to
    /// `sink`, on the step the conductor decided in: the episode of the
    /// invocation. A request without an episode (a chat reply, a title) has
    /// no step to count on, so its use counts on the task.
    pub fn with_reading_sink(mut self, sink: Arc<dyn ReadingSink>) -> Self {
        self.readings = Some(sink);
        self
    }

    /// Returns the invoker that runs `ReplyToChat` as an interactive chat.
    pub fn with_chat_mode(mut self, chat: ChatModeSetup) -> Self {
        self.chat = Some(chat);
        self
    }

    /// Returns the invoker adding `args` to every harness run; on a conflict
    /// they replace the arguments the adapter decided on.
    pub fn with_extra_args(mut self, args: AgentArgs) -> Self {
        self.extra_args = args;
        self
    }

    /// Returns the invoker with a registry of its own.
    pub fn with_harnesses(mut self, harnesses: HarnessRegistry) -> Self {
        self.harnesses = harnesses;
        self
    }

    /// Returns the invoker with `source` answering which harness it runs
    /// on, read at every invocation: a fixed name, the daemon's live
    /// selector, or a runner's [`LiveHarness`].
    pub fn with_default_harness_source(mut self, source: Arc<dyn DefaultHarnessSource>) -> Self {
        self.default_harness = source;
        self
    }

    /// Returns the invoker with the one definition every execution of its
    /// store runs: a task runner holds its workflow snapshot, not a
    /// catalogue to resolve names against.
    pub fn with_pinned_definition(mut self, definition: Arc<WorkflowDefinition>) -> Self {
        self.pinned_definition = Some(definition);
        self
    }

    /// Returns the invoker with its time limit derived from the configured
    /// `agent_timeout` (see the module documentation).
    pub fn with_agent_timeout(mut self, agent_timeout_secs: Option<u64>) -> Self {
        self.timeout = agent_timeout_secs.map_or(DEFAULT_CONDUCTOR_TIMEOUT, Duration::from_secs);
        self
    }

    /// Returns the invoker with a time limit of its own.
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// The scratch directory of `execution_id`'s conductor: the working
    /// directory of an isolated conductor, and the parent of every
    /// conductor's context directory.
    pub fn scratch_dir(&self, execution_id: &str) -> PathBuf {
        self.work
            .task_dir(execution_id)
            .join("conductor")
            .join("scratch")
    }

    /// The context directory of `execution_id`'s conductor, which every
    /// invocation empties and fills with its own context files (R13). The
    /// conductor actor runs one invocation at a time, so two never share it.
    pub fn context_dir(&self, execution_id: &str) -> PathBuf {
        self.scratch_dir(execution_id).join(CONTEXT_DIR)
    }

    /// Runs the conductor once for `invocation`: a chat reply on a harness
    /// that can continue a session resumes its thread's, and when the
    /// harness refuses that session it runs once more, fresh, with the
    /// thread's history in its context.
    pub async fn invoke_once(&self, invocation: &Invocation) -> InvocationOutcome {
        if invocation.request.purpose == ConductorPurpose::ReplyToChat {
            if let Some(setup) = &self.chat {
                return self.chat_turn(setup, invocation).await;
            }
        }
        let harness = self.default_harness.current_harness();
        let resume = invocation
            .thread_session
            .clone()
            .filter(|_| RESUMABLE_HARNESSES.contains(&harness.as_str()));
        let mut session_gone = false;
        if let Some(session) = resume {
            match self.run(invocation, &harness, Some(session)).await {
                Err(RunFailure::SessionRefused { message, gone }) => {
                    tracing::info!(
                        execution_id = %invocation.execution_id,
                        error = %message,
                        "conductor: the chat thread's session did not continue; answering fresh"
                    );
                    session_gone = gone;
                }
                ended => return outcome_of(ended, false),
            }
        }
        outcome_of(self.run(invocation, &harness, None).await, session_gone)
    }

    /// One harness run of the conductor, continuing the session `resume`
    /// when there is one.
    async fn run(
        &self,
        invocation: &Invocation,
        harness: &str,
        resume: Option<String>,
    ) -> Result<ConductorAnswer, RunFailure> {
        let adapter = self
            .harnesses
            .get(harness)
            .map_err(|error| RunFailure::Other(error.message))?;

        let execution = self
            .store
            .load_execution(&invocation.execution_id)
            .map_err(|error| format!("the execution could not be read: {error}"))?;

        // Every repository of a multi-repository task, side by side; a single
        // one is opened as before.
        let repositories = execution.workspace.repository_entries();
        let workspace = if repositories.len() > 1 {
            Path::new(execution.workspace.root_dir())
        } else {
            Path::new(&execution.workspace.path)
        };
        let access = match ConductorAccess::for_harness(harness) {
            ConductorAccess::ReadOnlyWorkspace if workspace.is_dir() => {
                ConductorAccess::ReadOnlyWorkspace
            }
            _ => ConductorAccess::Isolated,
        };
        let working_dir = match access {
            ConductorAccess::ReadOnlyWorkspace => workspace.to_path_buf(),
            ConductorAccess::Isolated => self.empty_scratch_dir(&execution.id)?,
        };

        let mut input = SnapshotInput::collect(
            &self.store,
            &ConductorStore::new(self.store.paths(), &execution.id),
            &execution,
            self.definition(&execution),
            access == ConductorAccess::Isolated,
        );
        input.request = Some(invocation.request.clone());
        if let Some(message) = &invocation.chat_message {
            // A fresh run is shown the thread's other entries instead of
            // the whole chat; a resumed session already holds the thread up
            // to its last answer, and is shown only what came after it.
            let thread = thread_without(input.chat, message);
            input.chat = if resume.is_some() {
                written_since_last_answer(thread)
            } else {
                thread
            };
        }
        input.chat_message = invocation.chat_message.clone();
        let snapshot = render(input);
        let descriptions = self.repository_descriptions(&execution);
        let listed: Vec<ConductorRepository> = repositories
            .iter()
            .map(|repository| {
                let description = descriptions.get(&repository.name).map(String::as_str);
                ConductorRepository::new(repository, description)
            })
            .collect();
        let prompt = conductor_prompt_for(
            invocation.request.purpose,
            access,
            &snapshot.core,
            &listed,
            Autopilot::of_payload(&invocation.request.payload),
        );

        let request = AgentRequest {
            context: Some(ContextFiles {
                dir: self.context_dir(&execution.id),
                files: snapshot.files,
            }),
            read_only_dirs: repositories
                .iter()
                .map(|repository| PathBuf::from(&repository.path))
                .collect(),
            answer_schema: Some(answer_schema(invocation.request.purpose)),
            timeout: Some(self.timeout),
            extra_args: agent_args_for(&self.extra_args, harness).to_vec(),
            resume_session: resume,
            ..conductor_request(&self.profile, prompt, working_dir)
        };
        let conversation = self
            .reading_tap(invocation, harness)
            .map_or_else(ConversationSink::none, |tap| {
                ConversationSink::none().with_readings(tap)
            });
        let ending = adapter
            .run(&request, RunObservers::conversation(&conversation))
            .await
            .map_err(|error| RunFailure::Other(error.message))?;

        let finished = match ending {
            AgentRunEnding::Finished(finished) => finished,
            AgentRunEnding::TimedOut => {
                return Err(RunFailure::Other(format!(
                    "the conductor's harness '{harness}' was still running after {}s and was \
                     killed",
                    self.timeout.as_secs_f64()
                )));
            }
        };
        if let Some(failure) = &finished.run.failure {
            let message = format!("the conductor's harness '{harness}' failed: {failure}");
            let gone = failure.contains(NO_CONVERSATION);
            return Err(if gone || finished.run.session_id.is_none() {
                RunFailure::SessionRefused { message, gone }
            } else {
                RunFailure::Other(message)
            });
        }

        let response = ConductorResponse::read(
            finished.run.structured_output,
            &finished.run.text,
            invocation.request.purpose,
        )
        .map_err(|error| error.to_string())?;
        Ok(ConductorAnswer {
            message: response.message.clone(),
            response: response.to_value(),
            session_id: finished
                .run
                .session_id
                .filter(|_| RESUMABLE_HARNESSES.contains(&harness)),
        })
    }

    /// Where the use the harness reports goes: the timeline entry of the
    /// invocation's episode, else the task, under a key of the invocation's
    /// own so that the readings of two runs stay apart.
    fn reading_tap(&self, invocation: &Invocation, harness: &str) -> Option<ReadingTap> {
        let sink = self.readings.as_ref()?;
        let key = invocation
            .request
            .episode
            .clone()
            .unwrap_or_else(|| task_conductor_key(&invocation.invocation_id));
        Some(ReadingTap::new(
            Arc::new(ConductorReadings(Arc::clone(sink))),
            invocation.execution_id.clone(),
            key,
            harness.to_string(),
        ))
    }

    /// The pinned definition's YAML and the outputs of the current state.
    fn definition(
        &self,
        execution: &WorkflowExecution,
    ) -> Result<(String, Vec<ChoiceDefinition>), String> {
        if let Some(definition) = &self.pinned_definition {
            return Ok(pinned_source(definition, execution));
        }
        let resolved =
            crate::tasks::resolve_definition(&self.catalog_dir, self.store.paths(), execution)
                .map_err(|error| error.to_string())?;
        let outputs = resolved
            .load()
            .ok()
            .and_then(|definition| {
                let state = execution.current_state.as_ref()?;
                definition
                    .states
                    .get(state)
                    .map(|state| state.choices.clone())
            })
            .unwrap_or_default();
        Ok((resolved.source, outputs))
    }

    /// What the workflow says each repository is for, by repository name.
    fn repository_descriptions(
        &self,
        execution: &WorkflowExecution,
    ) -> std::collections::BTreeMap<String, String> {
        if let Some(definition) = &self.pinned_definition {
            return definition.repository_descriptions();
        }
        crate::tasks::resolve_definition(&self.catalog_dir, self.store.paths(), execution)
            .ok()
            .and_then(|resolved| resolved.load().ok())
            .map(|definition| definition.repository_descriptions())
            .unwrap_or_default()
    }

    /// The scratch directory of `execution_id`, emptied: an isolated
    /// conductor starts from nothing every time.
    fn empty_scratch_dir(&self, execution_id: &str) -> Result<PathBuf, String> {
        let dir = self.scratch_dir(execution_id);
        empty_dir(&dir).map_err(|error| {
            format!(
                "the conductor's scratch directory {} could not be emptied: {error}",
                dir.display()
            )
        })?;
        Ok(dir)
    }
}

/// Chat mode: `ReplyToChat` as an interactive session (U7).
impl HarnessInvoker {
    /// One chat turn. The first message of a thread, and any message after
    /// a session was lost, opens a session with the opening prompt; a
    /// message in a live session is the operator's text alone. A session the
    /// harness refuses to resume, or a harness that cannot resume, gets a
    /// new session and a notice in the chat (R3). A harness that has no chat
    /// mode gets a notice and no run.
    async fn chat_turn(&self, setup: &ChatModeSetup, invocation: &Invocation) -> InvocationOutcome {
        let harness = self.default_harness.current_harness();
        let notes = &invocation.notes;
        if !chat_mode::supports_chat(&harness) {
            notes.notice_as_answer(chat_mode::unsupported_notice(&harness));
            return InvocationOutcome::Answered(ConductorAnswer::default());
        }
        let Some(message) = invocation.chat_message.as_ref() else {
            return InvocationOutcome::Failed {
                error: "a chat reply needs the operator's message".to_string(),
                resume_failed: false,
            };
        };
        // The token of the turn lives as long as this function: a turn that
        // ends in any way, an abort included, revokes it.
        let grant = setup
            .operations
            .as_ref()
            .map(|operations| operations.begin_turn(message.thread()));
        let resume = invocation
            .thread_session
            .clone()
            .filter(|_| chat_mode::resumes_sessions(&harness));
        let mut session_gone = false;
        if let Some(session) = resume {
            match self
                .chat_run(
                    setup,
                    invocation,
                    message,
                    &harness,
                    Some(session),
                    grant.as_deref(),
                )
                .await
            {
                Err(RunFailure::SessionRefused { message, gone }) => {
                    tracing::info!(
                        execution_id = %invocation.execution_id,
                        error = %message,
                        "conductor: the chat thread's session did not continue; starting a new one"
                    );
                    session_gone = gone;
                }
                ended => return outcome_of(ended, false),
            }
        }
        outcome_of(
            self.chat_run(setup, invocation, message, &harness, None, grant.as_deref())
                .await,
            session_gone,
        )
    }

    /// One harness run of a chat turn, continuing `resume` when there is
    /// one, else opening a session.
    async fn chat_run(
        &self,
        setup: &ChatModeSetup,
        invocation: &Invocation,
        message: &ChatEntry,
        harness: &str,
        resume: Option<String>,
        grant: Option<&(dyn TurnGrant + 'static)>,
    ) -> Result<ConductorAnswer, RunFailure> {
        let adapter = self
            .harnesses
            .get(harness)
            .map_err(|error| RunFailure::Other(error.message))?;
        let execution = self
            .store
            .load_execution(&invocation.execution_id)
            .map_err(|error| format!("the execution could not be read: {error}"))?;
        let paths = self.store.paths();
        let readable = paths.readable_paths(&setup.storage_root, &execution.id);
        let repositories = execution.workspace.repository_entries();
        let repository_paths: Vec<PathBuf> = repositories
            .iter()
            .map(|repository| PathBuf::from(&repository.path))
            .collect();
        std::fs::create_dir_all(&setup.own_dir).map_err(|error| {
            format!(
                "the conductor's directory {} could not be made: {error}",
                setup.own_dir.display()
            )
        })?;

        let prompt = match &resume {
            // A live session holds the opening prompt: the operator's text
            // and nothing else goes in.
            Some(_) => message.text.clone(),
            None => {
                let chat = ConductorStore::new(paths, &execution.id);
                let history = thread_has_history(&chat, message);
                if history {
                    invocation.notes.notice(NEW_SESSION_NOTICE);
                }
                let socket = setup.operations.as_ref().and_then(|ops| ops.socket());
                let runner_state =
                    std::fs::read_to_string(paths.runner_state_file(&execution.id)).ok();
                let descriptions = self.repository_descriptions(&execution);
                let listed: Vec<ConductorRepository> = repositories
                    .iter()
                    .map(|repository| {
                        let description = descriptions.get(&repository.name).map(String::as_str);
                        ConductorRepository::new(repository, description)
                    })
                    .collect();
                chat_mode::opening_prompt(&OpeningInput {
                    readable: &readable,
                    own_dir: &setup.own_dir,
                    chat_file: &chat.dir().join(crate::conductor::store::CHAT_FILE),
                    earlier_thread: history.then(|| message.thread()),
                    runner_state: runner_state.as_deref(),
                    repositories: &listed,
                    has_tools: grant.is_some() && socket.is_some(),
                    message: &message.text,
                })
            }
        };

        let mut unreadable = setup.internal_dirs.clone();
        unreadable.push(paths.internal_root().to_path_buf());
        unreadable.push(setup.home_dir.clone());
        let rules = PermissionRules::new(&readable, &repository_paths, unreadable);
        let servers = match (
            setup.operations.as_ref().and_then(|ops| ops.socket()),
            grant,
        ) {
            (Some(socket), Some(grant)) => vec![chat_mode::mcp_server(
                &setup.helper_program,
                &socket,
                grant.token(),
            )],
            _ => Vec::new(),
        };

        let request = AgentRequest {
            model: self.profile.model.clone(),
            effort: self.profile.effort.clone(),
            workspace_access: Some(WorkspaceAccess::ReadWrite),
            read_only_dirs: readable.iter().chain(&repository_paths).cloned().collect(),
            permission_grants: rules.allow.iter().map(|tool| (*tool).to_string()).collect(),
            disallowed_tools: rules.deny,
            mcp_servers: Some(servers),
            mcp_config_dir: Some(paths.internal_root().join("mcp-config")),
            timeout: Some(setup.timeout.unwrap_or(DEFAULT_CHAT_TIMEOUT)),
            extra_args: agent_args_for(&self.extra_args, harness).to_vec(),
            resume_session: resume,
            ..AgentRequest::new(prompt, setup.own_dir.clone())
        };
        let conversation = self
            .reading_tap(invocation, harness)
            .map_or_else(ConversationSink::none, |tap| {
                ConversationSink::none().with_readings(tap)
            });
        let ending = adapter
            .run(&request, RunObservers::conversation(&conversation))
            .await
            .map_err(|error| RunFailure::Other(error.message))?;

        let finished = match ending {
            AgentRunEnding::Finished(finished) => finished,
            AgentRunEnding::TimedOut => {
                return Err(RunFailure::Other(format!(
                    "the conductor's harness '{harness}' was still running after {}s and was \
                     killed",
                    request.timeout.map_or(0.0, |limit| limit.as_secs_f64())
                )));
            }
        };
        if let Some(failure) = &finished.run.failure {
            // The usage limit has a branch of its own: the session the
            // harness opened is worth keeping, and the operator is told when
            // to try again.
            if let Some(stop) = &finished.run.usage_limit_stop {
                if let Some(session) = finished
                    .run
                    .session_id
                    .as_deref()
                    .filter(|_| chat_mode::resumes_sessions(harness))
                {
                    invocation.notes.keep_session(session);
                }
                let when = stop.resets_at.map_or_else(String::new, |at| {
                    format!(" until {}", at.format("%Y-%m-%d %H:%M UTC"))
                });
                return Err(RunFailure::Other(format!(
                    "the conductor's harness '{harness}' stopped on its usage limit; it cannot \
                     answer{when}. Send the message again after the limit resets."
                )));
            }
            let message = format!("the conductor's harness '{harness}' failed: {failure}");
            let gone = failure.contains(NO_CONVERSATION);
            return Err(if gone || finished.run.session_id.is_none() {
                RunFailure::SessionRefused { message, gone }
            } else {
                RunFailure::Other(message)
            });
        }

        let text = if finished.run.text.trim().is_empty() {
            finished.run.reply.clone().unwrap_or_default()
        } else {
            finished.run.text.clone()
        };
        let text = chat_mode::plain_answer(&text);
        Ok(ConductorAnswer {
            message: (!text.is_empty()).then_some(text),
            // No JSON decision and no proposals in a chat (R4).
            response: serde_json::Value::Null,
            session_id: finished
                .run
                .session_id
                .filter(|_| chat_mode::resumes_sessions(harness)),
        })
    }
}

/// Whether the thread of `message` already holds an answer of the
/// conductor's: a session that opens now does not remember it.
fn thread_has_history(chat: &ConductorStore, message: &ChatEntry) -> bool {
    chat.read_chat().is_ok_and(|entries| {
        entries.iter().any(|entry| {
            entry.thread() == message.thread()
                && entry.id != message.id
                && entry.author == ChatAuthor::Conductor
                && entry.kind == ChatEntryKind::Message
        })
    })
}

/// Why one run of the conductor gave no answer.
enum RunFailure {
    /// The harness failed the run before it opened a session (the CLI
    /// stops before its first stream line), or said it found no
    /// conversation to continue: for a resumed session, the reason to
    /// answer fresh. A run that reported a session got as far as working in
    /// it, so it failed for another reason (a usage limit, too many turns).
    SessionRefused {
        /// Why.
        message: String,
        /// Whether the harness said the session is gone, so it is no use
        /// trying it again. A run that only failed to start may have failed
        /// for a passing reason, and the session stays.
        gone: bool,
    },
    /// Anything else, which a fresh run would not change.
    Other(String),
}

impl RunFailure {
    fn into_message(self) -> String {
        match self {
            Self::SessionRefused { message, .. } | Self::Other(message) => message,
        }
    }
}

impl From<String> for RunFailure {
    fn from(message: String) -> Self {
        Self::Other(message)
    }
}

/// What the claude CLI prints when asked to resume a session it does not
/// have.
const NO_CONVERSATION: &str = "No conversation found";

/// The outcome of the run that `ended` the invocation; `resume_failed`
/// says the harness found no conversation for the thread's session before
/// it, so the session is to be forgotten.
fn outcome_of(
    ended: Result<ConductorAnswer, RunFailure>,
    resume_failed: bool,
) -> InvocationOutcome {
    match ended {
        Ok(answer) => InvocationOutcome::Answered(answer),
        Err(failure) => InvocationOutcome::Failed {
            error: failure.into_message(),
            resume_failed,
        },
    }
}

/// The entries of `chat` in the thread of `message`, but the message
/// itself. Entries written after it count too: the conductor's answer to
/// an earlier message can come after a message sent before that answer.
fn thread_without(chat: Vec<ChatEntry>, message: &ChatEntry) -> Vec<ChatEntry> {
    chat.into_iter()
        .filter(|entry| entry.thread() == message.thread() && entry.id != message.id)
        .collect()
}

/// The entries of `thread` the session of the conductor's last answer may
/// not hold: what a gate, a failure or a decision wrote outside any chat
/// session, and a turn that ended in an error. All of them when it has no
/// answer yet.
///
/// The cut is the operator message the last answer replied to, not the
/// answer itself: what was written while the answer was being produced
/// (an undo, a confirmed proposal) sits before the answer but came after
/// the snapshot the session saw. The conductor's answers to that message
/// and to the messages before it are left out, as the session holds them.
fn written_since_last_answer(thread: Vec<ChatEntry>) -> Vec<ChatEntry> {
    let operator_messages: HashSet<&str> = thread
        .iter()
        .filter(|entry| entry.author == ChatAuthor::Operator)
        .map(|entry| entry.id.as_str())
        .collect();
    let answered = thread
        .iter()
        .rev()
        .filter(|entry| entry.author == ChatAuthor::Conductor && entry.kind != ChatEntryKind::Error)
        .find_map(|entry| {
            entry
                .in_reply_to
                .as_deref()
                .filter(|id| operator_messages.contains(id))
        });
    let Some(cut) = answered.and_then(|id| thread.iter().position(|entry| entry.id == id)) else {
        return thread;
    };
    let seen: HashSet<String> = thread[..=cut]
        .iter()
        .filter(|entry| entry.author == ChatAuthor::Operator)
        .map(|entry| entry.id.clone())
        .collect();
    thread
        .into_iter()
        .skip(cut + 1)
        .filter(|entry| {
            entry.author != ChatAuthor::Conductor
                || !entry
                    .in_reply_to
                    .as_deref()
                    .is_some_and(|id| seen.contains(id))
        })
        .collect()
}

impl ConductorInvoker for HarnessInvoker {
    fn invoke<'a>(
        &'a self,
        invocation: &'a Invocation,
    ) -> Pin<Box<dyn Future<Output = InvocationOutcome> + Send + 'a>> {
        Box::pin(self.invoke_once(invocation))
    }
}

/// The pinned `definition` as text for the snapshot, and the outputs of the
/// state `execution` is in.
fn pinned_source(
    definition: &WorkflowDefinition,
    execution: &WorkflowExecution,
) -> (String, Vec<ChoiceDefinition>) {
    let source = serde_yaml::to_string(definition)
        .or_else(|_| serde_json::to_string_pretty(definition))
        .unwrap_or_default();
    let outputs = execution
        .current_state
        .as_ref()
        .and_then(|state| definition.states.get(state))
        .map(|state| state.choices.clone())
        .unwrap_or_default();
    (source, outputs)
}

/// The run of the conductor in `working_dir`: the configured model tier and
/// effort (none means the harness's default), read-only, answering a choice.
fn conductor_request(
    profile: &ConductorProfile,
    prompt: String,
    working_dir: PathBuf,
) -> AgentRequest {
    AgentRequest {
        model: profile.model.clone(),
        effort: profile.effort.clone(),
        workspace_access: Some(WorkspaceAccess::ReadOnly),
        answer_shape: AnswerShape::Choice,
        ..AgentRequest::new(prompt, working_dir)
    }
}

#[cfg(test)]
mod conductor_profile_tests {
    use super::*;

    #[test]
    fn the_conductor_runs_read_only_on_the_configured_tier_and_effort() {
        let profile = ConductorProfile {
            model: Some("small".into()),
            effort: Some("low".into()),
        };
        let request = conductor_request(&profile, "p".into(), PathBuf::from("/w"));
        assert_eq!(request.model.as_deref(), Some("small"));
        assert_eq!(request.effort.as_deref(), Some("low"));
        assert_eq!(request.workspace_access, Some(WorkspaceAccess::ReadOnly));

        let request = conductor_request(&ConductorProfile::default(), "p".into(), "/w".into());
        assert!(request.model.is_none() && request.effort.is_none());
    }
}
