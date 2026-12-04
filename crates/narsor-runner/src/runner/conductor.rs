//! The conductor inside a task runner (U5).
//!
//! The conductor is the same module the daemon hosts for its own
//! executions ([`crate::conductor`]); what differs is what it runs on. The
//! runner has no catalogue and no selector: its conductor reads the workflow
//! snapshot of the launch spec and runs on the runner's [`LiveHarness`] —
//! the installation's default its control plane last handed it (U7), or the
//! harness the task was created with until then. The same handle is what
//! the runner's agent actions without a harness of their own start on.
//!
//! # Available or not, looked at again on every switch
//!
//! A conductor needs its harness in the task's own environment: the base
//! image brings the binary, not Narsor. So the runner looks for it when it
//! starts, and again whenever its live harness changes. Found, the
//! conductor is attached to the Engine; not found, it is not, the snapshot
//! says why (`conductor_available = false`), and a step that fails goes to
//! the owner as it is, with no diagnosis and no proposals. The Engine is
//! never attached to a conductor that cannot run, so it never waits for
//! one. The runner only ever switches to a harness it found, so a conductor
//! that became available stays so.
//!
//! # Passes the conductor starts
//!
//! The conductor's one retry of a failed step (R21) is a pass of its own.
//! It runs in [`RunnerPasses`], beside the pass the runner starts itself,
//! and counts as running work everywhere the runner asks: it keeps a pause
//! waiting for its step boundary, defers owner input, and is what an
//! interrupt drops.

use std::ffi::OsString;
use std::path::Path;
use std::sync::{Arc, Mutex};

use tokio::sync::Notify;
use tokio::task::JoinHandle;

use super::operations::ChatEndpoint;
use super::preflight::{find_on_path, is_executable};
use super::storage::TaskStorage;
use super::Session;
use crate::conductor::assembly::{build, restore_at_startup};
use crate::conductor::chat_mode::{ChatModeSetup, ChatOperations};
use crate::conductor::{
    ConductorInvoker, ConductorRegistry, HarnessInvoker, LiveHarness, PassLauncher, MAIN_THREAD_ID,
};
use crate::controller_client::ConductorReadRequest;
use crate::domain::{WorkflowDefinition, WorkflowExecution};
use crate::engine::{Engine, HarnessRegistry};
use narsor_exec::config::AgentArgs;

/// The conductor of one runner, and whether it can run right now.
pub(super) struct ConductorHost {
    engine: Arc<Engine>,
    registry: Arc<ConductorRegistry>,
    /// Whether the registry is attached to the Engine: once, the first time
    /// its harness can run.
    attached: bool,
    /// The startup restoration asked for while the conductor could not run,
    /// carried out when it can.
    restore_due: bool,
    unavailable: Option<String>,
    harness: Arc<LiveHarness>,
    passes: Arc<RunnerPasses>,
    /// Where a harness binary is looked for.
    probe: HarnessProbe,
    /// The endpoint the chat turns issue tokens into; the session listens
    /// on it. `None` when the conductor was built without chat mode.
    chat_endpoint: Option<Arc<ChatEndpoint>>,
}

/// The environment variable that overrides the time limit of one chat turn,
/// in seconds (60 to 14400). A turn can clone and push, so its default is
/// longer than an automatic invocation's.
pub(super) const CHAT_TIMEOUT_ENV: &str = "NARSOR_CONDUCTOR_CHAT_TIMEOUT_SECS";

/// The time limit [`CHAT_TIMEOUT_ENV`] asks for; `None` for a value that is
/// absent or out of bounds.
fn chat_timeout_override(value: Option<&str>) -> Option<std::time::Duration> {
    value
        .and_then(|value| value.trim().parse::<u64>().ok())
        .filter(|seconds| (60..=14_400).contains(seconds))
        .map(std::time::Duration::from_secs)
}

/// The program that serves the conductor's tools: this binary, run with the
/// helper subcommand.
fn helper_program() -> std::path::PathBuf {
    std::env::current_exe().unwrap_or_else(|_| std::path::PathBuf::from("narsor-runner"))
}

impl ConductorHost {
    /// Assembles the conductor of the task on `storage` over `engine`,
    /// running on `harness`; attached to the Engine when that harness can
    /// run here.
    ///
    /// A per-task choice an older version kept on the storage is not read.
    pub(super) fn assemble(
        engine: &Arc<Engine>,
        storage: &TaskStorage,
        harness: Arc<LiveHarness>,
        definition: &Arc<WorkflowDefinition>,
        extra_args: AgentArgs,
        profile: narsor_exec::conductor::ConductorProfile,
    ) -> Self {
        let endpoint = Arc::new(ChatEndpoint::default());
        let mut chat = ChatModeSetup::new(
            storage.root(),
            storage.conductor_own_dir(),
            helper_program(),
        );
        chat.home_dir = storage.home_dir();
        chat.internal_dirs = vec![storage.bookkeeping_dir()];
        chat.operations = Some(Arc::clone(&endpoint) as Arc<dyn ChatOperations>);
        chat.timeout = chat_timeout_override(std::env::var(CHAT_TIMEOUT_ENV).ok().as_deref());
        let invoker = HarnessInvoker::new(
            engine.store().clone(),
            storage.root(),
            storage.conductor_work_dir(),
        )
        .with_chat_mode(chat)
        .with_default_harness_source(harness.clone())
        .with_extra_args(extra_args)
        .with_profile(profile)
        .with_reading_sink(engine.reading_sink())
        .with_pinned_definition(Arc::clone(definition));
        let mut host = Self::assemble_with(
            engine,
            harness,
            definition,
            Arc::new(invoker),
            HarnessProbe::process(),
        );
        host.chat_endpoint = Some(endpoint);
        host
    }

    /// The endpoint the chat turns issue tokens into, when there is one.
    pub(super) fn chat_endpoint(&self) -> Option<Arc<ChatEndpoint>> {
        self.chat_endpoint.clone()
    }

    /// [`Self::assemble`] with the conductor run by `invoker`, and harness
    /// binaries looked for by `probe`.
    pub(super) fn assemble_with(
        engine: &Arc<Engine>,
        harness: Arc<LiveHarness>,
        definition: &Arc<WorkflowDefinition>,
        invoker: Arc<dyn ConductorInvoker>,
        probe: HarnessProbe,
    ) -> Self {
        let passes = Arc::new(RunnerPasses::new(Arc::clone(definition)));
        let registry = build(
            engine,
            invoker,
            Some(Arc::clone(&passes) as Arc<dyn PassLauncher>),
        );
        let mut host = Self {
            engine: Arc::clone(engine),
            registry,
            attached: false,
            restore_due: false,
            unavailable: None,
            harness,
            passes,
            probe,
            chat_endpoint: None,
        };
        let unavailable = host.probe.unavailable(&host.harness.get());
        host.refresh(unavailable);
        host
    }

    /// Where this conductor looks for a harness binary.
    pub(super) fn probe(&self) -> &HarnessProbe {
        &self.probe
    }

    /// Takes in whether the live harness can run here, after it changed —
    /// `unavailable` is [`harness_unavailable`]'s answer for it; attaches
    /// the conductor the first time it can.
    pub(super) fn refresh(&mut self, unavailable: Option<String>) {
        self.unavailable = unavailable;
        match &self.unavailable {
            Some(reason) => tracing::info!(%reason, "no conductor runs for this task"),
            None if !self.attached => {
                self.engine.attach_conductor(&self.registry);
                self.attached = true;
                if std::mem::take(&mut self.restore_due) {
                    restore_at_startup(&self.registry);
                }
            }
            None => {}
        }
    }

    /// The conductor, or why there is none, worded for the owner.
    pub(super) fn registry(&self) -> Result<&Arc<ConductorRegistry>, String> {
        match &self.unavailable {
            None => Ok(&self.registry),
            Some(reason) => Err(format!("this task has no conductor: {reason}")),
        }
    }

    /// Why there is no conductor; `None` while there is one.
    pub(super) fn unavailable_reason(&self) -> Option<&str> {
        self.unavailable.as_deref()
    }

    /// The harness the conductor runs on.
    pub(super) fn harness(&self) -> String {
        self.harness.get()
    }

    /// The passes the conductor started.
    pub(super) fn passes(&self) -> &Arc<RunnerPasses> {
        &self.passes
    }

    /// Serves again what the conductor left unfinished (run after the
    /// runner's own recovery, like the daemon's startup hook) — now, or once
    /// the conductor can run.
    pub(super) fn restore_at_startup(&mut self) {
        if self.attached {
            restore_at_startup(&self.registry);
        } else {
            self.restore_due = true;
        }
    }
}

/// Where a harness binary is looked for: this process's `PATH`, or (in a
/// test) a given one.
#[derive(Debug, Clone, Default)]
pub(super) struct HarnessProbe {
    /// `None` reads this process's `PATH` on every look.
    path: Option<OsString>,
}

impl HarnessProbe {
    /// Looks on this process's `PATH`.
    pub(super) fn process() -> Self {
        Self { path: None }
    }

    /// Looks on `path` only.
    #[cfg(test)]
    pub(super) fn on_path(path: impl Into<OsString>) -> Self {
        Self {
            path: Some(path.into()),
        }
    }

    /// Why `harness` cannot run in this environment, when it cannot: an
    /// unknown name, or a binary that is not there.
    pub(super) fn unavailable(&self, harness: &str) -> Option<String> {
        let registry = HarnessRegistry::defaults();
        let adapter = match registry.get(harness) {
            Ok(adapter) => adapter,
            Err(error) => return Some(error.message),
        };
        let program = adapter.program();
        let found = if program.contains('/') {
            is_executable(Path::new(program))
        } else {
            self.path
                .clone()
                .or_else(|| std::env::var_os("PATH"))
                .is_some_and(|path| find_on_path(program, &path).is_some())
        };
        (!found).then(|| format!("the harness '{harness}' needs '{program}', which is not on PATH"))
    }
}

/// The pass the conductor started (its one retry of a failed step), the
/// way the runner's own pass is kept: one at a time, because only one pass
/// holds the execution's claim.
pub(super) struct RunnerPasses {
    definition: Arc<WorkflowDefinition>,
    active: Mutex<Option<JoinHandle<()>>>,
    ended: Arc<Notify>,
}

impl RunnerPasses {
    fn new(definition: Arc<WorkflowDefinition>) -> Self {
        Self {
            definition,
            active: Mutex::new(None),
            ended: Arc::new(Notify::new()),
        }
    }

    /// Whether a pass of the conductor's is still running.
    pub(super) fn active(&self) -> bool {
        self.lock().as_ref().is_some_and(|pass| !pass.is_finished())
    }

    /// Takes the pass out, to stop it.
    pub(super) fn take(&self) -> Option<JoinHandle<()>> {
        self.lock().take()
    }

    /// Stops the pass, if one runs, without waiting for it to let go.
    pub(super) fn abort(&self) {
        if let Some(pass) = self.lock().as_ref() {
            pass.abort();
        }
    }

    /// Resolves once a pass of the conductor's has ended.
    pub(super) async fn ended(&self) {
        self.ended.notified().await;
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Option<JoinHandle<()>>> {
        self.active
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

impl PassLauncher for RunnerPasses {
    fn definition(
        &self,
        _execution: &WorkflowExecution,
    ) -> std::result::Result<WorkflowDefinition, String> {
        Ok((*self.definition).clone())
    }

    fn launch(
        &self,
        _execution_id: &str,
        pass: std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>,
    ) {
        let ended = Arc::clone(&self.ended);
        let handle = tokio::spawn(async move {
            pass.await;
            ended.notify_one();
        });
        *self.lock() = Some(handle);
    }
}

#[cfg(test)]
mod chat_timeout_tests {
    use super::*;

    #[test]
    fn the_chat_time_limit_can_be_set_within_bounds_only() {
        let seconds = |value| chat_timeout_override(value).map(|limit| limit.as_secs());

        assert_eq!(seconds(Some("7200")), Some(7200));
        assert_eq!(seconds(Some(" 60 ")), Some(60));
        for refused in [None, Some("59"), Some("14401"), Some("soon"), Some("")] {
            assert_eq!(seconds(refused), None, "{refused:?}");
        }
    }
}

impl Session {
    /// Writes the owner's message to the conductor in the chat thread
    /// `thread_id` (the main thread when none is named), or in a new thread
    /// when `new_thread` is set; its answer follows in the same thread. A
    /// thread that does not exist is not created by a message to it.
    /// Starting a thread whose id is taken is refused, unless that thread
    /// has no entries: an earlier start that failed after it created the
    /// thread (and perhaps titled it) but before it wrote the message.
    pub(super) fn conductor_chat(
        &self,
        execution_id: &str,
        thread_id: Option<&str>,
        new_thread: bool,
        text: &str,
    ) -> Result<(), String> {
        let actor = self
            .conductor
            .registry()?
            .actor(execution_id)
            .map_err(|error| error.to_string())?;
        let thread = if new_thread {
            let id = thread_id.map_or_else(|| uuid::Uuid::new_v4().to_string(), str::to_string);
            // A client picks the id of the thread it starts: one that is
            // taken would merge this conversation into an older one. A
            // thread with no entries is a start whose message was never
            // written, which a retry with the same id finishes.
            let store = actor.store();
            let taken = id == MAIN_THREAD_ID
                || (store
                    .thread(&id)
                    .map_err(|error| error.to_string())?
                    .is_some()
                    && !store
                        .read_chat_thread(&id, 0)
                        .map_err(|error| error.to_string())?
                        .is_empty());
            if taken {
                return Err(format!("the conductor already has a chat thread '{id}'"));
            }
            actor
                .create_thread_with_id(&id)
                .map_err(|error| error.to_string())?
                .id
        } else {
            // The main thread always exists, so a thread list that cannot be
            // read does not keep the owner from writing in it.
            let id = thread_id.unwrap_or(MAIN_THREAD_ID);
            let known = id == MAIN_THREAD_ID
                || actor
                    .store()
                    .thread(id)
                    .map_err(|error| error.to_string())?
                    .is_some();
            if !known {
                return Err(format!("the conductor has no chat thread '{id}'"));
            }
            id.to_string()
        };
        actor
            .post_chat(&thread, text.trim())
            .map(|_| ())
            .map_err(|error| error.to_string())
    }

    /// Carries out a proposal of the conductor's, and drives the pass that
    /// carrying it out may start. A proposal some request already settled
    /// is refused, with how it was settled.
    pub(super) fn confirm_proposal(
        &mut self,
        execution_id: &str,
        proposal_id: &str,
    ) -> Result<(), String> {
        let registry = Arc::clone(self.conductor.registry()?);
        let confirmed = registry
            .confirm_proposal(&self.definition, execution_id, proposal_id)
            .map_err(|error| error.to_string())?;
        if confirmed.outcome.repeated {
            return Err(already_settled(&confirmed.outcome.message));
        }
        if let Some(pass) = confirmed.pass {
            self.spawn_pass(pass);
        }
        Ok(())
    }

    /// Turns a proposal down.
    pub(super) fn reject_proposal(
        &self,
        execution_id: &str,
        proposal_id: &str,
    ) -> Result<(), String> {
        let outcome = self
            .conductor
            .registry()?
            .reject_proposal(execution_id, proposal_id)
            .map_err(|error| error.to_string())?;
        if outcome.repeated {
            return Err(already_settled(&outcome.message));
        }
        Ok(())
    }

    /// Takes back a chosen output of the conductor's. A pass driving the
    /// execution is stopped first, as the daemon's undo does.
    pub(super) async fn undo_decision(
        &self,
        execution_id: &str,
        decision_id: &str,
    ) -> Result<(), String> {
        let registry = Arc::clone(self.conductor.registry()?);
        let own_pass = self.pass.as_ref().map(JoinHandle::abort_handle);
        let passes = Arc::clone(self.conductor.passes());
        registry
            .undo_decision(&self.definition, execution_id, decision_id, move || {
                if let Some(pass) = own_pass {
                    pass.abort();
                }
                passes.abort();
            })
            .await
            .map(|_| ())
            .map_err(|error| error.to_string())
    }

    /// Uploads the conductor's state an owner waits for.
    pub(super) async fn serve_conductor_read(&mut self, request: ConductorReadRequest) {
        let Some(execution_id) = self.execution_id.clone() else {
            return;
        };
        let describe = self.describe_conductor();
        super::reader::serve_conductor_read(
            &mut self.link,
            &self.timing,
            self.engine.store(),
            &execution_id,
            request,
            describe,
        )
        .await;
    }

    /// What an owner's read of the conductor says beside the stored state:
    /// the harness it runs on, or why there is none.
    pub(super) fn describe_conductor(
        &self,
    ) -> impl FnOnce(crate::conductor::ConductorView) -> crate::conductor::ConductorView {
        let unavailable = self.conductor.unavailable_reason().map(str::to_string);
        let harness = self.conductor.harness();
        move |view| match unavailable {
            None => view.available_on(harness),
            Some(reason) => view.without_conductor(reason),
        }
    }
}

fn already_settled(message: &str) -> String {
    format!("the proposal was already settled: {message}")
}
