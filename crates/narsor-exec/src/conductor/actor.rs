//! One actor per execution: the conductor's only writer and its queue
//! (KTD2, KTD11).
//!
//! # What the actor serializes
//!
//! Every write to the conductor's store of one execution — the state file,
//! a chat line — happens under the actor's lock, so two operators posting at
//! once cannot interleave their lines or lose each other's update of
//! `state.json`. Invocations are serialized too, differently: one worker
//! task drains the queue, so at most one invocation runs at a time for an
//! execution, whoever asked for it.
//!
//! # The queue
//!
//! Two priorities. Automatic triggers (F1, F3) go before anything an
//! operator asked for (chat, gate annotations), in the order each class was
//! accepted. A request is durable from the moment it is accepted: chat
//! requests *are* the unanswered operator messages of `chat.jsonl`, and every
//! other request sits in `state.json`'s `queue` until its invocation ends.
//! That is what lets [`ConductorActor::open`] rebuild the queue after a
//! restart.
//!
//! # Interrupting an invocation
//!
//! An invocation runs in a task of its own, so it can be stopped without
//! stopping the worker:
//!
//! * an advisory one (chat, annotation, F3 — KTD10) through the registry of
//!   advisory interrupts, which is separate from the API's `active_tasks`
//!   and never holds a handle to an engine pass;
//! * one somebody waits for ([`ConductorActor::invoke`], F1 inline under
//!   the pass's claim) by dropping the wait: interrupting the pass drops it,
//!   and the invocation is aborted with it;
//! * a gate's summary by itself, once the gate it summarizes is no longer
//!   pending.
//!
//! A request nobody needs any more by its turn — its waiter gone, its gate
//! closed — is taken off the queue without running at all.
//!
//! An interrupted label rescue keeps its marker in `state.json`: it did not
//! finish, and what that means for the execution is the startup hook's to
//! decide (U10). An interrupted advisory one — a diagnosis (F3) included —
//! simply ends, and whoever waited for it concludes (U11).

use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use chrono::Utc;
use serde_json::Value;
use tokio::sync::oneshot;
use tokio::task::AbortHandle;
use uuid::Uuid;

use crate::conductor::chat::{chat_answer, conclude_annotation, still_pending, ProposalContext};
use crate::conductor::chat_mode::TurnNotes;
use crate::conductor::store::{
    thread_title, ChatAuthor, ChatEntry, ChatEntryKind, ChatThread, ConductorState, ConductorStore,
    PendingInvocation, QueuedRequest, MAIN_THREAD_ID,
};
use crate::conductor::title::conclude_title;
use crate::conductor::workspace_watch::WorkspaceWatch;
use crate::domain::{ConductorOutcome, ConductorTrigger, EventData, ExecutionId};
use crate::engine::Engine;
use crate::persistence::Result;

/// One invocation of the conductor, as the invoker receives it.
#[derive(Debug, Clone)]
pub struct Invocation {
    /// The invocation's id, as `ConductorStarted`/`Finished` name it.
    pub invocation_id: String,
    /// The execution it is about.
    pub execution_id: ExecutionId,
    /// What was asked for.
    pub request: QueuedRequest,
    /// The operator message it answers, for a chat request.
    pub chat_message: Option<ChatEntry>,
    /// The harness session the conductor last answered the chat message's
    /// thread in, to continue it; none for any other request.
    pub thread_session: Option<String>,
    /// How many invocations were counted for the request's episode,
    /// including this one — 1 on a first try, 2 on the one repeat R24
    /// allows. Always 1 for a request without an episode.
    pub attempt: u32,
    /// What a chat invocation leaves for the actor besides its outcome:
    /// notices for the thread, and a session to keep after a failure. Empty
    /// for every other request.
    pub notes: Arc<TurnNotes>,
}

/// How many invocations R24 allows an automatic trigger's episode: the
/// first, and one repeat after a failure.
pub const MAX_AUTOMATIC_ATTEMPTS: u32 = 2;

/// How often a running gate summary looks whether its gate is still
/// pending.
const GATE_WATCH_INTERVAL: Duration = Duration::from_millis(200);

/// What the conductor answered (KTD6).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ConductorAnswer {
    /// Its message for the chat, if it has one.
    pub message: Option<String>,
    /// Its structured response, already checked for the invocation's
    /// purpose: read it back with
    /// [`crate::conductor::ConductorResponse::from_value`].
    pub response: Value,
    /// The harness session it answered in, when its harness can continue
    /// one: the next chat message of the same thread resumes it.
    pub session_id: Option<String>,
}

/// How one invocation ended.
#[derive(Debug, Clone, PartialEq)]
pub enum InvocationOutcome {
    /// The conductor answered.
    Answered(ConductorAnswer),
    /// It could not answer (R24): a process error, a timeout, a response
    /// that does not parse or is not allowed for the purpose.
    Failed {
        /// Why.
        error: String,
        /// Whether the harness said, before this failure, that it found no
        /// conversation for the chat thread's session: the session is then
        /// forgotten, so the thread's next message does not try it again.
        /// A session that only failed to start for a passing reason stays.
        resume_failed: bool,
    },
    /// It was stopped before it answered.
    Interrupted,
}

impl InvocationOutcome {
    /// The outcome as `ConductorFinished` records it.
    pub fn event_outcome(&self) -> ConductorOutcome {
        match self {
            Self::Answered(_) => ConductorOutcome::Completed,
            Self::Failed { .. } => ConductorOutcome::Failed,
            Self::Interrupted => ConductorOutcome::Interrupted,
        }
    }

    fn error(&self) -> Option<String> {
        match self {
            Self::Failed { error, .. } => Some(error.clone()),
            _ => None,
        }
    }
}

/// The seam through which the conductor is actually run (U9).
///
/// Everything around an invocation — queueing, the marker, the counters,
/// the events, the chat entries, and R24's one repeat — is the actor's; an
/// invoker only turns one [`Invocation`] into an outcome, once, and never
/// retries by itself. [`Invocation::attempt`] says which try it is.
///
/// Hand-rolled async for `dyn` dispatch, the same way
/// [`crate::engine::ActionExecutor`] does it.
pub trait ConductorInvoker: Send + Sync {
    /// Runs the conductor once for `invocation`.
    fn invoke<'a>(
        &'a self,
        invocation: &'a Invocation,
    ) -> Pin<Box<dyn Future<Output = InvocationOutcome> + Send + 'a>>;
}

/// Handles to the advisory invocations under way, per execution (KTD10).
///
/// Deliberately a registry of its own rather than entries in the API's
/// `active_tasks`: those hold the engine pass of an execution, and an
/// advisory invocation runs while no pass does — or while one does, and
/// must then not replace its handle.
#[derive(Debug, Default)]
pub struct AdvisoryInterrupts {
    running: Mutex<HashMap<ExecutionId, (String, AbortHandle)>>,
}

impl AdvisoryInterrupts {
    /// Stops the advisory invocation running for `execution_id`, if one is.
    /// Returns whether there was one.
    pub fn interrupt(&self, execution_id: &str) -> bool {
        match self.lock().remove(execution_id) {
            Some((_, handle)) => {
                handle.abort();
                true
            }
            None => false,
        }
    }

    /// Whether an advisory invocation runs for `execution_id`.
    pub fn is_running(&self, execution_id: &str) -> bool {
        self.lock().contains_key(execution_id)
    }

    fn register(&self, execution_id: &str, invocation_id: &str, handle: AbortHandle) {
        self.lock().insert(
            execution_id.to_string(),
            (invocation_id.to_string(), handle),
        );
    }

    fn unregister(&self, execution_id: &str, invocation_id: &str) {
        let mut running = self.lock();
        if running
            .get(execution_id)
            .is_some_and(|(current, _)| current == invocation_id)
        {
            running.remove(execution_id);
        }
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<ExecutionId, (String, AbortHandle)>> {
        self.running
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// The two-priority queue of one execution (KTD11).
///
/// Automatic triggers first, each class in the order it was accepted.
#[derive(Debug, Default)]
pub struct InvocationQueue<T> {
    automatic: VecDeque<(QueuedRequest, T)>,
    operator: VecDeque<(QueuedRequest, T)>,
}

impl<T> InvocationQueue<T> {
    /// An empty queue.
    pub fn new() -> Self {
        Self {
            automatic: VecDeque::new(),
            operator: VecDeque::new(),
        }
    }

    /// Adds `request` behind every request of its class.
    pub fn push(&mut self, request: QueuedRequest, item: T) {
        if request.trigger.is_automatic() {
            self.automatic.push_back((request, item));
        } else {
            self.operator.push_back((request, item));
        }
    }

    /// Takes the request to serve next.
    pub fn pop(&mut self) -> Option<(QueuedRequest, T)> {
        self.automatic
            .pop_front()
            .or_else(|| self.operator.pop_front())
    }

    /// Whether a request with this id waits.
    pub fn contains(&self, request_id: &str) -> bool {
        self.automatic
            .iter()
            .chain(self.operator.iter())
            .any(|(request, _)| request.request_id == request_id)
    }

    /// How many requests wait.
    pub fn len(&self) -> usize {
        self.automatic.len() + self.operator.len()
    }

    /// Whether nothing waits.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// What travels with a queued request in memory only.
#[derive(Debug, Default)]
struct Attachment {
    /// The operator message a chat request answers.
    chat: Option<ChatEntry>,
    /// Whoever waits for the outcome (F1 inline).
    waiter: Option<oneshot::Sender<InvocationOutcome>>,
}

struct Inner {
    state: ConductorState,
    queue: InvocationQueue<Attachment>,
    worker_running: bool,
}

/// The conductor of one execution.
pub struct ConductorActor {
    execution_id: ExecutionId,
    store: ConductorStore,
    engine: Arc<Engine>,
    invoker: Arc<dyn ConductorInvoker>,
    advisory: Arc<AdvisoryInterrupts>,
    inner: Mutex<Inner>,
}

impl ConductorActor {
    /// Opens the actor of `execution_id` over its store, rebuilding its
    /// queue from disk; the worker starts with the first request, or with
    /// [`ConductorActor::start`].
    ///
    /// Rebuilding follows the restart matrix for the requests an operator
    /// asked for: an advisory invocation a restart cut short loses its
    /// marker and is simply served again, and every unanswered chat message
    /// is queued in the order it was written. Automatic requests (F1, F3)
    /// and their markers are left exactly as they are on disk — whether
    /// they run again is not the conductor's to decide alone (U10, U11); see
    /// [`ConductorActor::parked_automatic`].
    pub fn open(
        engine: Arc<Engine>,
        invoker: Arc<dyn ConductorInvoker>,
        advisory: Arc<AdvisoryInterrupts>,
        execution_id: &str,
    ) -> Result<Self> {
        let store = ConductorStore::new(engine.store().paths(), execution_id);
        let mut state = store.load_state()?;

        if state
            .pending
            .as_ref()
            .is_some_and(|pending| !pending.request.trigger.is_automatic())
        {
            state.pending = None;
            store.save_state(&state)?;
        }

        let mut queue = InvocationQueue::new();
        for request in &state.queue {
            if !request.trigger.is_automatic() {
                queue.push(request.clone(), Attachment::default());
            }
        }
        for message in store.unanswered_chat()? {
            if queue.contains(&message.id) {
                continue;
            }
            queue.push(
                QueuedRequest::for_chat(&message),
                Attachment {
                    chat: Some(message),
                    waiter: None,
                },
            );
        }

        Ok(Self {
            execution_id: execution_id.to_string(),
            store,
            engine,
            invoker,
            advisory,
            inner: Mutex::new(Inner {
                state,
                queue,
                worker_running: false,
            }),
        })
    }

    /// The execution this actor serves.
    pub fn execution_id(&self) -> &str {
        &self.execution_id
    }

    /// The store it writes.
    pub fn store(&self) -> &ConductorStore {
        &self.store
    }

    /// The conductor's state as the actor holds it.
    pub fn state(&self) -> ConductorState {
        self.lock().state.clone()
    }

    /// How many requests wait, not counting the one under way.
    pub fn queued(&self) -> usize {
        self.lock().queue.len()
    }

    /// The automatic requests (F1, F3) found on disk that this actor does
    /// not serve by itself, with the marker of one that was under way.
    pub fn parked_automatic(&self) -> (Vec<QueuedRequest>, Option<PendingInvocation>) {
        let inner = self.lock();
        let requests = inner
            .state
            .queue
            .iter()
            .filter(|request| request.trigger.is_automatic())
            .filter(|request| !inner.queue.contains(&request.request_id))
            .cloned()
            .collect();
        let pending = inner
            .state
            .pending
            .clone()
            .filter(|pending| pending.request.trigger.is_automatic());
        (requests, pending)
    }

    /// Starts serving whatever the queue holds, if it holds anything and
    /// the worker is not already running.
    pub fn start(self: &Arc<Self>) {
        let mut inner = self.lock();
        self.ensure_worker(&mut inner);
    }

    /// Writes the operator's chat `text` in the thread `thread_id` and
    /// queues its answer (F4). The first message of a thread other than the
    /// main one gives it its title.
    ///
    /// Returns the entry as written, with its sequence: the order entries
    /// are accepted in is the order they are written in.
    pub fn post_chat(
        self: &Arc<Self>,
        thread_id: &str,
        text: impl Into<String>,
    ) -> Result<ChatEntry> {
        let text = text.into();
        let mut inner = self.lock();
        let untitled = if thread_id == MAIN_THREAD_ID {
            false
        } else {
            let Some(thread) = self.store.thread(thread_id)? else {
                return Err(self.store.no_thread(thread_id));
            };
            thread.title.is_empty()
        };
        let title = untitled.then(|| thread_title(&text));
        let entry = self.store.append_chat(
            ChatEntry::new(ChatAuthor::Operator, ChatEntryKind::Message, text).in_thread(thread_id),
        )?;
        // The title follows the message, so a message that was not written
        // leaves the thread untitled for the next try.
        if let Some(title) = title {
            self.store.set_thread_title(thread_id, &title)?;
        }
        inner.queue.push(
            QueuedRequest::for_chat(&entry),
            Attachment {
                chat: Some(entry.clone()),
                waiter: None,
            },
        );
        self.ensure_worker(&mut inner);
        Ok(entry)
    }

    /// Creates a chat thread, with no title until its first message.
    pub fn create_thread(&self) -> Result<ChatThread> {
        let _inner = self.lock();
        self.store.create_thread()
    }

    /// Creates the chat thread `thread_id`, or returns the one that already
    /// has the id.
    pub fn create_thread_with_id(&self, thread_id: &str) -> Result<ChatThread> {
        let _inner = self.lock();
        self.store.create_thread_with_id(thread_id)
    }

    /// Writes a chat entry of the conductor's (a decision, a proposal) —
    /// one that asks for no answer.
    pub fn append_chat(&self, entry: ChatEntry) -> Result<ChatEntry> {
        let _inner = self.lock();
        self.store.append_chat(entry)
    }

    /// Queues `request` durably, without waiting for its outcome.
    pub fn submit(self: &Arc<Self>, request: QueuedRequest) -> Result<()> {
        self.enqueue(request, None)
    }

    /// Queues `request` and waits for its outcome — for the F1 inline
    /// invocation, which runs under the engine pass's claim (KTD10).
    ///
    /// Dropping the returned future (interrupting the pass) aborts the
    /// invocation. The request is served in its turn: an invocation already
    /// under way finishes first.
    pub async fn invoke(self: &Arc<Self>, request: QueuedRequest) -> Result<InvocationOutcome> {
        let (sender, receiver) = oneshot::channel();
        self.enqueue(request, Some(sender))?;
        Ok(receiver.await.unwrap_or(InvocationOutcome::Interrupted))
    }

    /// Changes the conductor's state under the actor's lock and saves it
    /// (the counters, the used retries, the saved decisions of U9–U12).
    pub fn update_state<R>(&self, change: impl FnOnce(&mut ConductorState) -> R) -> Result<R> {
        let mut inner = self.lock();
        let mut next = inner.state.clone();
        let result = change(&mut next);
        self.store.save_state(&next)?;
        inner.state = next;
        Ok(result)
    }

    fn enqueue(
        self: &Arc<Self>,
        request: QueuedRequest,
        waiter: Option<oneshot::Sender<InvocationOutcome>>,
    ) -> Result<()> {
        let mut inner = self.lock();
        let mut next = inner.state.clone();
        next.queue.push(request.clone());
        self.store.save_state(&next)?;
        inner.state = next;
        inner.queue.push(request, Attachment { chat: None, waiter });
        self.ensure_worker(&mut inner);
        Ok(())
    }

    fn ensure_worker(self: &Arc<Self>, inner: &mut Inner) {
        if inner.worker_running || inner.queue.is_empty() {
            return;
        }
        inner.worker_running = true;
        let actor = Arc::clone(self);
        tokio::spawn(async move { actor.drain().await });
    }

    /// Serves the queue until it is empty.
    async fn drain(self: Arc<Self>) {
        loop {
            let next = {
                let mut inner = self.lock();
                match inner.queue.pop() {
                    Some(next) => next,
                    None => {
                        inner.worker_running = false;
                        return;
                    }
                }
            };
            let (request, attachment) = next;
            if let Err(error) = self.serve(request, attachment).await {
                tracing::warn!(
                    execution_id = %self.execution_id,
                    error = %error,
                    "conductor: could not record an invocation"
                );
            }
        }
    }

    /// Serves one request: one invocation, and for a failed automatic one
    /// its one repeat (R24).
    ///
    /// The repeat lives here rather than in the invoker so that it is
    /// counted like the first try — durably, before it runs ([`Self::begin`])
    /// — and a restart in between knows it was already spent. Each try is an
    /// invocation of its own, with its own `ConductorStarted`/`Finished`. A
    /// try counted as the second by an earlier run of the daemon gets no
    /// repeat, and neither does a chat or an annotation, whose failure is an
    /// error entry and nothing more (KTD12).
    async fn serve(&self, request: QueuedRequest, attachment: Attachment) -> Result<()> {
        let Attachment {
            chat,
            waiter: mut waiter_slot,
        } = attachment;
        if self.is_abandoned(&request, waiter_slot.as_ref()) {
            return self.drop_request(&request);
        }
        // What the answer's proposals are about: the execution as the
        // conductor is about to see it (KTD9).
        let context = match request.trigger {
            ConductorTrigger::Chat => ProposalContext::of(self.engine.store(), &self.execution_id),
            _ => ProposalContext::default(),
        };

        // A chat turn can change the workspace behind the agents' backs; see
        // `workspace_watch`.
        let watch = match &chat {
            Some(_) => WorkspaceWatch::begin(&self.engine, &self.execution_id).await,
            None => None,
        };

        let mut tries = 0;
        let (invocation, outcome) = loop {
            tries += 1;
            let invocation = self.begin(request.clone(), chat.clone())?;
            self.record(EventData::ConductorStarted {
                invocation_id: invocation.invocation_id.clone(),
                trigger: invocation.request.trigger,
                purpose: invocation.request.purpose,
                episode: invocation.request.episode.clone(),
            });

            let outcome = self.run(&invocation, waiter_slot.as_mut()).await;

            let repeat = matches!(outcome, InvocationOutcome::Failed { .. })
                && invocation.request.trigger.is_automatic()
                && tries < MAX_AUTOMATIC_ATTEMPTS
                && invocation.attempt < MAX_AUTOMATIC_ATTEMPTS;
            if !repeat {
                break (invocation, outcome);
            }
            // The request stays queued and the next `begin` replaces the
            // marker, so a restart right here serves the repeat.
            self.record(EventData::ConductorFinished {
                invocation_id: invocation.invocation_id.clone(),
                outcome: outcome.event_outcome(),
                error: outcome.error(),
            });
        };

        if let Some(notice) = match watch {
            Some(watch) => watch.finish().await,
            None => None,
        } {
            invocation.notes.notice(notice);
        }
        self.finish(&invocation, &outcome, &context)?;
        self.record(EventData::ConductorFinished {
            invocation_id: invocation.invocation_id.clone(),
            outcome: outcome.event_outcome(),
            error: outcome.error(),
        });

        if let Some(waiter) = waiter_slot {
            let _ = waiter.send(outcome);
        }
        Ok(())
    }

    /// Whether `request` is not worth an invocation any more:
    ///
    /// * nobody waits for it any more — the pass that asked for it inline
    ///   (F1) was interrupted while it was queued behind another
    ///   invocation. Serving it would count an R24 attempt for its episode
    ///   and abort straight away, spending the repeat the pass that carries
    ///   the rescue on is owed;
    /// * it summarizes a gate the execution no longer waits on — the
    ///   operator answered it, or it was closed otherwise, while the
    ///   summary was queued (R30);
    /// * this build does not know what asked for it: a request a newer
    ///   build queued, or one an older build queued for the conductor's
    ///   removed step profiling. There is nothing to ask the conductor.
    fn is_abandoned(
        &self,
        request: &QueuedRequest,
        waiter: Option<&oneshot::Sender<InvocationOutcome>>,
    ) -> bool {
        if waiter.is_some_and(oneshot::Sender::is_closed) {
            return true;
        }
        if request.trigger == ConductorTrigger::Unrecognized {
            return true;
        }
        request.trigger == ConductorTrigger::Annotation
            && !still_pending(
                self.engine.store(),
                &self.execution_id,
                request.episode.as_deref().unwrap_or_default(),
            )
    }

    /// Takes an abandoned `request` off the durable queue without serving
    /// it: no attempt is counted, no marker written, no event recorded. A
    /// label rescue's marker from an earlier, interrupted invocation stays
    /// as it is — the pass that carries the rescue on reads it (U10).
    fn drop_request(&self, request: &QueuedRequest) -> Result<()> {
        tracing::debug!(
            execution_id = %self.execution_id,
            request_id = %request.request_id,
            trigger = ?request.trigger,
            "conductor: dropped a request nobody needs any more"
        );
        let mut inner = self.lock();
        let mut next = inner.state.clone();
        next.queue
            .retain(|queued| queued.request_id != request.request_id);
        if next != inner.state {
            self.store.save_state(&next)?;
            inner.state = next;
        }
        Ok(())
    }

    /// Writes the marker — and, for an automatic trigger, counts the
    /// attempt — before anything runs, so a restart knows what was under
    /// way (R24: the counter moves *before* the invocation).
    fn begin(&self, request: QueuedRequest, chat: Option<ChatEntry>) -> Result<Invocation> {
        let mut inner = self.lock();
        let mut next = inner.state.clone();

        let attempt = match (&request.episode, request.trigger.is_automatic()) {
            (Some(episode), true) => {
                let count = next.invocation_attempts.entry(episode.clone()).or_insert(0);
                *count += 1;
                *count
            }
            _ => 1,
        };
        let thread_session = chat
            .as_ref()
            .and_then(|message| self.thread_of(message))
            .and_then(|thread| thread.session_id);
        let invocation_id = Uuid::new_v4().to_string();
        next.pending = Some(PendingInvocation {
            invocation_id: invocation_id.clone(),
            request: request.clone(),
            started_at: Utc::now(),
        });
        self.store.save_state(&next)?;
        inner.state = next;

        Ok(Invocation {
            invocation_id,
            execution_id: self.execution_id.clone(),
            request,
            chat_message: chat,
            thread_session,
            attempt,
            notes: Arc::default(),
        })
    }

    /// The thread of the chat `message`, for the session to continue. A
    /// thread list that cannot be read only costs the message that
    /// session: it runs fresh, with the thread's history, and is answered.
    fn thread_of(&self, message: &ChatEntry) -> Option<ChatThread> {
        match self.store.thread(message.thread()) {
            Ok(thread) => thread,
            Err(error) => {
                tracing::warn!(
                    execution_id = %self.execution_id,
                    thread_id = message.thread(),
                    %error,
                    "conductor: could not read the chat thread; answering fresh"
                );
                None
            }
        }
    }

    /// Runs the invocation in a task of its own, so it can be aborted.
    async fn run(
        &self,
        invocation: &Invocation,
        waiter: Option<&mut oneshot::Sender<InvocationOutcome>>,
    ) -> InvocationOutcome {
        let invoker = Arc::clone(&self.invoker);
        let owned = invocation.clone();
        let task = tokio::spawn(async move { invoker.invoke(&owned).await });

        let advisory = invocation.request.trigger.is_advisory();
        if advisory {
            self.advisory.register(
                &self.execution_id,
                &invocation.invocation_id,
                task.abort_handle(),
            );
        }
        let abort = task.abort_handle();

        let nobody_waits = async {
            match waiter {
                Some(waiter) => waiter.closed().await,
                None => std::future::pending().await,
            }
        };
        let joined = tokio::select! {
            joined = task => Some(joined),
            () = nobody_waits => {
                // Nobody waits any more: the pass that asked was
                // interrupted, and the invocation goes with it.
                abort.abort();
                None
            }
            () = self.gate_closed(&invocation.request) => {
                // The gate it summarizes was answered or closed: the
                // summary would be dropped anyway (R30).
                abort.abort();
                None
            }
        };

        if advisory {
            self.advisory
                .unregister(&self.execution_id, &invocation.invocation_id);
        }

        match joined {
            Some(Ok(outcome)) => outcome,
            Some(Err(error)) if !error.is_cancelled() => InvocationOutcome::Failed {
                error: format!("the conductor's invocation panicked: {error}"),
                resume_failed: false,
            },
            Some(Err(_)) | None => InvocationOutcome::Interrupted,
        }
    }

    /// Resolves once the gate an annotation `request` summarizes is no
    /// longer pending; never for any other request.
    async fn gate_closed(&self, request: &QueuedRequest) {
        if request.trigger != ConductorTrigger::Annotation {
            return std::future::pending().await;
        }
        let key = request.episode.as_deref().unwrap_or_default();
        loop {
            tokio::time::sleep(GATE_WATCH_INTERVAL).await;
            if !still_pending(self.engine.store(), &self.execution_id, key) {
                return;
            }
        }
    }

    /// Records what the invocation left behind: the chat's answer and its
    /// proposals, a gate's summary, the request taken off the queue, the
    /// marker cleared.
    fn finish(
        &self,
        invocation: &Invocation,
        outcome: &InvocationOutcome,
        context: &ProposalContext,
    ) -> Result<()> {
        let mut inner = self.lock();

        if let Some(message) = &invocation.chat_message {
            let notes = invocation.notes.take();
            for text in notes.notices {
                let mut notice = ChatEntry::new(ChatAuthor::Conductor, ChatEntryKind::Notice, text);
                if notes.notice_is_answer {
                    notice = notice.replying_to(&message.id);
                }
                self.store.append_chat(notice.in_thread(message.thread()))?;
            }
            if !notes.notice_is_answer {
                for entry in chat_answer(message, outcome, context) {
                    self.store.append_chat(entry.in_thread(message.thread()))?;
                }
            }
            self.keep_thread_session(
                invocation,
                message.thread(),
                outcome,
                notes.session.as_deref(),
            );
        }
        if invocation.request.trigger == ConductorTrigger::Annotation {
            conclude_annotation(
                self.engine.store(),
                &self.store,
                &invocation.request,
                outcome,
            )?;
        }

        if invocation.request.trigger == ConductorTrigger::Title {
            conclude_title(&self.store, outcome)?;
        }
        let mut next = inner.state.clone();
        next.queue
            .retain(|queued| queued.request_id != invocation.request.request_id);
        // Only the label rescue's marker outlives an interruption: the pass
        // that carries the rescue on reads it (U10). A diagnosis (F3) is
        // concluded by whoever waited for it, and owed again after a restart
        // from the execution's own record (U11).
        let keeps_marker = invocation.request.trigger == ConductorTrigger::OutputRescue
            && *outcome == InvocationOutcome::Interrupted;
        if !keeps_marker {
            next.pending = None;
        }
        self.store.save_state(&next)?;
        inner.state = next;
        Ok(())
    }

    /// Keeps the session a chat answer of `thread_id` came from, for the
    /// thread's next message. An answer from no session — a harness that
    /// cannot continue one — and a session the harness found no
    /// conversation for forget the stored one, so no later message tries it
    /// again; any other failure keeps it. A session that
    /// cannot be kept only costs that message its memory: it runs fresh,
    /// with the thread's history.
    ///
    /// A chat turn that failed after the harness opened its session — on a
    /// usage limit — names that session in `kept`, so the next message
    /// resumes it instead of opening a new one.
    fn keep_thread_session(
        &self,
        invocation: &Invocation,
        thread_id: &str,
        outcome: &InvocationOutcome,
        kept: Option<&str>,
    ) {
        let session_id = match outcome {
            InvocationOutcome::Answered(answer) => answer.session_id.as_deref(),
            InvocationOutcome::Failed {
                resume_failed: true,
                ..
            } => None,
            InvocationOutcome::Failed { .. } => match kept {
                Some(session) => Some(session),
                None => return,
            },
            InvocationOutcome::Interrupted => return,
        };
        if session_id.is_none() && invocation.thread_session.is_none() {
            return;
        }
        if let Err(error) = self.store.set_thread_session(thread_id, session_id) {
            tracing::warn!(
                execution_id = %self.execution_id,
                thread_id,
                %error,
                "conductor: could not keep the session of a chat thread"
            );
        }
    }

    fn record(&self, data: EventData) {
        if let Err(error) = self.engine.record_event(&self.execution_id, data) {
            tracing::warn!(
                execution_id = %self.execution_id,
                error = %error,
                "conductor: could not record an event"
            );
        }
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}
