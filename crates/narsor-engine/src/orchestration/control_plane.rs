//! The control plane's task orchestration API (KTD1, KTD3).
//!
//! Two kinds of caller mutate a task, with different authority:
//!
//! * the **owner** changes desired state ([`ControlPlane::command`]). No
//!   controller lease is involved — desired state belongs to the control
//!   plane alone — but every command is idempotent by key and may carry the
//!   generation it expects;
//! * a **controller** reports what it observed ([`ControlPlane::report`]),
//!   fenced by the server's lease epoch, the task's current desired
//!   generation and the resource's own version, so stale, reordered and
//!   duplicated reports are refused or absorbed.
//!
//! Every mutation of a task runs under that task's lock, reads the record,
//! applies a pure transition ([`super::lifecycle`]) and commits through the
//! store's protocol (see [`super::store`]), so concurrent callers serialize
//! and none loses another's update.

use super::archive_headers::{self, ArchiveHeader, ARCHIVE_HEADER_VERSION};
use super::error::{OrchestrationError, Result};
use super::gate_exit::{
    hold_for_owner_stop, rebind_exit_commands, settle_after_owner_stop, CancelledExit,
};
use super::lifecycle::{command_effect, observation_effect, CommandEffect, ObservationEffect};
use super::model::{
    archived_timeline, slot_release_extension_threshold, ArchiveTombstone, ArchivedRun,
    BackendLease, CommandActor, CommandOutcome, CommandReceipt, CommandRequest, ControllerReport,
    EnvironmentRefreshRequest, LeaseToken, MaterialChange, NewTask, Observation, ObservedState,
    OwnerCommand, OwnerRef, ReaderLease, ReportOutcome, ResumeState, RunnerState, SlotReleaseClass,
    SlotReleaseReason, TaskAssignment, TaskEvent, TaskEventKind, TaskOutcome, TaskRecord,
    TaskUsageWait, WorkloadLoss, BACKEND_LEASE_VERSION, TASK_RECORD_VERSION,
};
use super::operator_commands::settle_open_stop;
use super::position::{key_after, key_at};
use super::resume::{
    auto_resume_key, count_loss, loss_from_history, owner_slot_release_key, slot_release_key,
    ResumePolicy,
};
use super::runner_state::redeclare_gates;
use super::store::{archived_at, OrchestrationStore, TimelineWrite};
use crate::controller_protocol::error::ProtocolResult;
use crate::controller_protocol::service::archived_summary;
use crate::domain::{ResolvedEnvironment, TaskId};
use crate::engine::Timeline;
use crate::persistence::{ExecutionStore, ServerStatePaths};
use chrono::{DateTime, Duration, Utc};
use std::path::PathBuf;
use std::sync::Arc;

/// Source of "now" for timestamps and lease expiry; injectable for tests.
pub trait Clock: Send + Sync + std::fmt::Debug {
    /// The current time.
    fn now(&self) -> DateTime<Utc>;
}

/// The wall clock.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> DateTime<Utc> {
        Utc::now()
    }
}

/// What [`ControlPlane::recover`] did at startup.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct OrchestrationRecovery {
    /// Orphaned temporary files of interrupted writes that were removed.
    pub removed_temp_files: Vec<PathBuf>,
    /// Events that had been committed in a record but not yet appended to
    /// the log, and were appended now: `(task, sequence)`.
    pub republished_events: Vec<(TaskId, u64)>,
    /// Leftovers of the material store (U9) that were removed: uploads a
    /// crash interrupted before they became materials, and materials of
    /// tasks archived before their purge completed.
    pub removed_material_leftovers: Vec<PathBuf>,
    /// Tasks interrupted (or unknown) before losses were remembered, whose
    /// loss was read from their event log so the resume policy can judge
    /// it like any other.
    pub adopted_losses: Vec<TaskId>,
    /// Archived tasks whose old events were deleted from the event log:
    /// `(task, number of events)`.
    pub pruned_event_logs: Vec<(TaskId, usize)>,
    /// Tasks moved into the archive folder: `Archived` tasks whose move a
    /// crash cut short or that an earlier build archived in place, and
    /// archived records this build cannot read, moved as they are.
    pub archived_moves: Vec<TaskId>,
    /// Archived tasks whose header was missing, not current or marked as
    /// pending, and was written now.
    pub written_headers: Vec<TaskId>,
    /// Records of an earlier version converted to the current one: the
    /// timeline moved out of the record into files of its own.
    pub converted_records: Vec<TaskId>,
    /// Records of an earlier version whose conversion failed: they stay
    /// readable as they are, and the next start tries again.
    pub unconverted_records: Vec<TaskId>,
    /// Tasks whose stored gates now hold what their pinned workflow
    /// declares: gates stored when the runner named the queue.
    pub redeclared_gates: Vec<TaskId>,
    /// Unarchived tasks whose environment the server assembled before
    /// Phase B: at zero the compatibility path for them can go.
    // R25: old-spec compatibility — remove when every task created before
    // Phase B is archived or refreshed; see
    // docs/follow-ups/2026-12-12-remove-server-assembled-environment.md
    pub server_assembled_tasks: usize,
}

/// Whether a mutation changed the record.
// A short-lived return value of one closure: boxing the event gains nothing.
#[allow(clippy::large_enum_variant)]
pub(crate) enum Mutation<T> {
    /// Nothing to write; the value is returned as is.
    Unchanged(T),
    /// Commit a new revision described by this event.
    Changed(TaskEventKind, T),
}

/// Durable, platform-neutral task orchestration on the state root.
#[derive(Debug, Clone)]
pub struct ControlPlane {
    store: OrchestrationStore,
    clock: Arc<dyn Clock>,
    resume_policy: ResumePolicy,
}

impl ControlPlane {
    /// A control plane on `paths`, using the wall clock.
    pub fn new(paths: ServerStatePaths) -> Self {
        Self::with_clock(paths, Arc::new(SystemClock))
    }

    /// A control plane with an explicit clock.
    pub fn with_clock(paths: ServerStatePaths, clock: Arc<dyn Clock>) -> Self {
        Self {
            store: OrchestrationStore::new(paths),
            clock,
            resume_policy: ResumePolicy::default(),
        }
    }

    /// Replaces how workload losses are counted for the automatic resume.
    pub fn with_resume_policy(mut self, policy: ResumePolicy) -> Self {
        self.resume_policy = policy;
        self
    }

    /// How workload losses are counted for the automatic resume.
    pub fn resume_policy(&self) -> &ResumePolicy {
        &self.resume_policy
    }

    /// The underlying file store.
    pub fn store(&self) -> &OrchestrationStore {
        &self.store
    }

    /// "Now" by this control plane's clock — the one lease expiry and
    /// observation staleness are judged by.
    pub fn now(&self) -> DateTime<Utc> {
        self.clock.now()
    }

    /// Creates a queued task, idempotently.
    ///
    /// Repeating the same request returns the existing record unchanged; the
    /// same task id with a different launch spec or owner
    /// is a [`OrchestrationError::TaskConflict`] — a retry must never
    /// silently re-point an existing task.
    pub fn create_task(&self, request: NewTask) -> Result<TaskRecord> {
        if !request.launch_spec.digest_is_valid() {
            return Err(OrchestrationError::InvalidLaunchSpec(request.task_id));
        }
        let _creation = self.store.lock_creation()?;
        if self.store.task_exists(&request.task_id)? {
            let existing = self.store.load_task(&request.task_id)?;
            return if same_creation(&existing, &request) || same_request(&existing, &request) {
                Ok(existing)
            } else {
                Err(OrchestrationError::TaskConflict(request.task_id))
            };
        }

        // Both numbers count above the active tasks only. The key orders the
        // queue, and it also follows the time of creation. The queue number
        // only breaks ties between equal keys, so it may repeat the number
        // of an archived task. No separate counter file could drift from the
        // records it numbers.
        let _schedule = self.store.lock_schedule()?;
        let (mut queue_sequence, mut last_key) = (0, None);
        for task in self.store.list_tasks()? {
            queue_sequence = queue_sequence.max(task.queue_sequence);
            last_key = last_key.max(Some(task.position_key));
        }
        let queue_sequence = queue_sequence + 1;
        let now = self.clock.now();
        let position_key = key_after(key_at(now), last_key);
        // An observer's task says so from its first event on (R19).
        let created = match &request.provenance {
            Some(provenance) => TaskEventKind::CreatedByObserver {
                provenance: provenance.clone(),
            },
            None => TaskEventKind::Created,
        };
        let record = TaskRecord {
            record_version: TASK_RECORD_VERSION,
            owner: request.owner,
            assignment: TaskAssignment {
                resource_key: request.task_id.to_string(),
            },
            launch_spec: request.launch_spec,
            position_key,
            legacy_rank: None,
            legacy_priority: None,
            created_at: now,
            state_since: Some(now),
            queue_sequence,
            runner_state: RunnerState::Queued,
            generation: 1,
            revision: 1,
            resources_may_exist: false,
            last_report_epoch: None,
            observed: None,
            archive: None,
            commands: Vec::new(),
            runner: None,
            inputs: Vec::new(),
            operator_commands: Vec::new(),
            operator_command_counter: 0,
            retired_command_keys: Vec::new(),
            reservation: None,
            queue: None,
            request_digest: request.request_digest,
            running_since: None,
            workload_epoch: None,
            resume: ResumeState::default(),
            slot_release_due_at: None,
            usage_wait: None,
            slot_hold_until: None,
            limit_stop_accepted: false,
            reader_lease: None,
            resume_message: None,
            resume_message_taken: Vec::new(),
            environment_refresh_requested: None,
            watched_gate: None,
            exiting_gates: Vec::new(),
            owner_stop: false,
            provenance: request.provenance,
            runtime: request.runtime,
            archived_run: None,
            outcome: None,
            history: None,
            last_event: TaskEvent {
                sequence: 1,
                task_id: request.task_id.clone(),
                at: now,
                runner_state: RunnerState::Queued,
                generation: 1,
                kind: created,
            },
            task_id: request.task_id,
        };

        let _task = self.store.lock_new_task(&record.task_id)?;
        if !self.store.create_task(&record)? {
            // Unreachable while every creator holds the creation lock, but a
            // record that appeared anyway must not be overwritten.
            return Err(OrchestrationError::TaskConflict(record.task_id));
        }
        self.store.publish_last_event(&record)?;
        Ok(record)
    }

    /// Loads one task.
    pub fn task(&self, task_id: &TaskId) -> Result<TaskRecord> {
        self.store.load_task(task_id)
    }

    /// Every task, in queue order.
    pub fn list_tasks(&self) -> Result<Vec<TaskRecord>> {
        self.store.list_tasks()
    }

    /// The task's control-plane events after the cursor `after` (0 = all).
    pub fn events_since(&self, task_id: &TaskId, after: u64) -> Result<Vec<TaskEvent>> {
        self.store.events_since(task_id, after)
    }

    /// Applies an owner command, idempotently by its key.
    ///
    /// A retry with the same key and command returns the original receipt and
    /// writes nothing; the same key for a different command is
    /// [`OrchestrationError::IdempotencyKeyReused`]. Archive wins over every
    /// state; on a task no controller ever accepted it completes at once,
    /// since resources that were never created count as already deleted.
    ///
    /// An owner command that takes the task out of `Interrupted`/`Unknown`
    /// is the owner's decision and resets its resume state (R6); one the
    /// resume policy issued ([`super::model::CommandActor::Policy`]) only
    /// consumes the planned attempt and keeps the count. A policy command is
    /// a `Resume` of a task whose attempt is due
    /// ([`TaskRecord::auto_resume_due`]) and nothing else; its receipt is
    /// announced as [`TaskEventKind::AutoResumed`] instead of
    /// `OwnerCommandAccepted`, in the same mutation. A policy `Resume` keyed
    /// [`super::resume::usage_resume_key`] ends a wait for the usage limit
    /// instead: it needs [`TaskRecord::usage_resume_due`] and is announced
    /// as [`TaskEventKind::UsageWaitResumed`].
    ///
    /// Any resume ends a task's wait for the usage limit, and the owner's
    /// pause removes it, also from a task already stopped to wait (the
    /// task stays stopped).
    pub fn command(&self, task_id: &TaskId, request: CommandRequest) -> Result<CommandOutcome> {
        self.command_routed(task_id, request, false)
    }

    /// [`Self::command`] with the scheduler's decision on where a resume of
    /// a `Stopped` task goes: `queue_resume` sends it back to the queue
    /// (`Queued`, no reservation) instead of straight to `Provisioning`,
    /// because no slot is free. The task keeps its position
    /// key, so it waits at the place the owner gave it. Decided by the
    /// caller under the schedule lock.
    pub(crate) fn command_routed(
        &self,
        task_id: &TaskId,
        request: CommandRequest,
        queue_resume: bool,
    ) -> Result<CommandOutcome> {
        let (task, (receipt, replayed, cancelled)) = self.mutate(task_id, |record, now| {
            let mut cancelled = None;
            if let Some(receipt) = record.receipt(&request.idempotency_key) {
                if receipt.command != request.command
                    || receipt.expected_generation != request.expected_generation
                {
                    return Err(OrchestrationError::IdempotencyKeyReused {
                        task_id: record.task_id.clone(),
                        key: request.idempotency_key.clone(),
                        original: receipt.command,
                        requested: request.command,
                    });
                }
                return Ok(Mutation::Unchanged((receipt.clone(), true, None)));
            }
            if let Some(expected) = request.expected_generation {
                record.check_generation(expected)?;
            }
            let usage_resume = request
                .idempotency_key
                .starts_with(super::resume::USAGE_RESUME_KEY_PREFIX);
            let policy_may_act = match request.command {
                OwnerCommand::Resume if usage_resume => record.usage_resume_due(now),
                OwnerCommand::Resume => record.auto_resume_due(now),
                OwnerCommand::Pause => {
                    record.slot_release_due(now)
                        || (request
                            .idempotency_key
                            .starts_with(super::resume::LIMIT_STOP_KEY_PREFIX)
                            && record.limit_stop_candidate())
                }
                _ => false,
            };
            // The owner's early release is allowed only while the task waits
            // for the owner; a stale or other client cannot release the slot
            // of a task that works.
            if request.command == OwnerCommand::ReleaseSlot
                && (request.actor == CommandActor::Policy
                    || !(record.slot_release_pending() || record.holds_stopped_slot()))
            {
                return Err(OrchestrationError::IllegalCommand {
                    task_id: record.task_id.clone(),
                    command: request.command,
                    runner_state: record.runner_state,
                });
            }
            if request.actor == CommandActor::Policy && !policy_may_act {
                return Err(OrchestrationError::IllegalCommand {
                    task_id: record.task_id.clone(),
                    command: request.command,
                    runner_state: record.runner_state,
                });
            }
            let event = match request.actor {
                CommandActor::Owner => TaskEventKind::OwnerCommandAccepted {
                    command: request.command,
                    idempotency_key: request.idempotency_key.clone(),
                },
                // A lowered limit asks the task to stop: planned now, decided
                // at the safe point (see `decide_limit_stop`).
                CommandActor::Policy
                    if request.command == OwnerCommand::Pause
                        && request
                            .idempotency_key
                            .starts_with(super::resume::LIMIT_STOP_KEY_PREFIX) =>
                {
                    TaskEventKind::SlotReleaseScheduled { due_at: now }
                }
                CommandActor::Policy if request.command == OwnerCommand::Pause => {
                    TaskEventKind::SlotReleased {
                        reason: record
                            .slot_release_class()
                            .map(SlotReleaseClass::release_reason)
                            .unwrap_or(SlotReleaseReason::GraceElapsed),
                    }
                }
                CommandActor::Policy if usage_resume => TaskEventKind::UsageWaitResumed,
                CommandActor::Policy => TaskEventKind::AutoResumed {
                    attempt: if record.resume.last_loss_uncounted {
                        0
                    } else {
                        record.resume.consecutive_losses.max(1)
                    },
                    limit: self.resume_policy.limit(),
                    loss_reason: record
                        .resume
                        .last_loss
                        .as_ref()
                        .and_then(|loss| loss.reason.clone()),
                },
            };

            let owner_pause =
                request.command == OwnerCommand::Pause && request.actor == CommandActor::Owner;
            let effect = match command_effect(record.runner_state, request.command) {
                // The owner's pause of a task stopped to wait for its usage
                // limit: the task stays stopped, and the planned resume is
                // removed below.
                CommandEffect::Illegal
                    if owner_pause
                        && record.runner_state == RunnerState::Stopped
                        && record.usage_wait.is_some() =>
                {
                    CommandEffect::Transition(RunnerState::Stopped)
                }
                effect => effect,
            };
            match effect {
                CommandEffect::Illegal => {
                    return Err(OrchestrationError::IllegalCommand {
                        task_id: record.task_id.clone(),
                        command: request.command,
                        runner_state: record.runner_state,
                    })
                }
                // Recorded for the audit trail; the tombstone already holds.
                CommandEffect::ArchiveConverged => {}
                CommandEffect::Transition(next) => {
                    let previous = record.runner_state;
                    // No free slot: the resume waits in the queue at its own
                    // key, holding nothing. Only the owner's move changes
                    // the order.
                    let next = if queue_resume
                        && previous == RunnerState::Stopped
                        && next == RunnerState::Provisioning
                    {
                        record.reservation = None;
                        record.queue = None;
                        RunnerState::Queued
                    } else {
                        next
                    };
                    // The owner's pause of a task that waits for the owner
                    // keeps the slot until the wait would end; any other
                    // command (a resume, an archive, `ReleaseSlot`) ends a
                    // hold. Read before the state changes.
                    let slot_hold = (owner_pause && record.slot_release_pending())
                        .then_some(record.slot_release_due_at)
                        .flatten()
                        .filter(|due_at| *due_at > now);
                    record.generation += 1;
                    record.runner_state = next;
                    // The accepted safe point belongs to the pause it was
                    // accepted for; any other way out of it ends it.
                    if next != RunnerState::PauseRequested {
                        record.limit_stop_accepted = false;
                    }
                    record.slot_hold_until = slot_hold;
                    // A new desired state ends whatever the last snapshot
                    // made the policy wait for.
                    record.slot_release_due_at = None;
                    // A resume, by the owner or at the planned time, ends the
                    // wait for the usage limit, and the owner's pause removes
                    // the planned resume: the owner decides from then on.
                    if request.command == OwnerCommand::Resume || owner_pause {
                        record.usage_wait = None;
                    }
                    if owner_pause
                        && request
                            .idempotency_key
                            .starts_with(super::resume::STOP_PAUSE_KEY_PREFIX)
                    {
                        cancelled = hold_for_owner_stop(record, now);
                    }
                    // A person continues (or archives) the task: the stop's
                    // hold ends. A runner lost while it stopped took the
                    // exits it had with it.
                    if matches!(
                        request.command,
                        OwnerCommand::Start | OwnerCommand::Resume | OwnerCommand::Archive
                    ) {
                        if matches!(previous, RunnerState::Interrupted | RunnerState::Unknown) {
                            cancelled = settle_after_owner_stop(record, now);
                        }
                        record.owner_stop = false;
                    }
                    if matches!(request.command, OwnerCommand::Start | OwnerCommand::Resume) {
                        rebind_exit_commands(record);
                    }
                    // Nothing else may read the storage the task's own
                    // runner is about to take (R15): the reader's lease
                    // ends in the very mutation that resumes or archives.
                    record.reader_lease = None;
                    if matches!(previous, RunnerState::Interrupted | RunnerState::Unknown) {
                        leave_loss(record, request.actor);
                    }
                    if matches!(next, RunnerState::Provisioning | RunnerState::Queued) {
                        self.order_launch(record)?;
                    }
                    if request.command == OwnerCommand::Archive {
                        let steps = match record.archived_run {
                            Some(_) => None,
                            None => self.store.reported_steps(record)?,
                        };
                        archive(
                            record,
                            previous,
                            steps.as_ref(),
                            &request.idempotency_key,
                            request.force,
                            now,
                        );
                    }
                }
            }

            let receipt = CommandReceipt {
                idempotency_key: request.idempotency_key.clone(),
                command: request.command,
                expected_generation: request.expected_generation,
                accepted_at: now,
                generation_after: record.generation,
                runner_state_after: record.runner_state,
                revision: record.revision + 1,
                actor: request.actor,
            };
            record.commands.push(receipt.clone());
            Ok(Mutation::Changed(event, (receipt, false, cancelled)))
        })?;
        self.note_cancelled_exit(task_id, cancelled.as_ref());
        Ok(CommandOutcome {
            receipt,
            task,
            replayed,
        })
    }

    /// The resume policy resumes a task interrupted at `generation` whose
    /// attempt is due: a `Resume` with [`CommandActor::Policy`], keyed
    /// [`auto_resume_key`]`(generation)` and expecting that generation.
    ///
    /// Idempotent like any command: a second pass before the controller
    /// acted replays the receipt. An owner command that came first moved
    /// the generation, so the policy's is refused with `StaleGeneration`.
    /// No capacity check: an interrupted task still holds its slot, and the
    /// resume keeps it.
    pub fn auto_resume(&self, task_id: &TaskId, generation: u64) -> Result<CommandOutcome> {
        self.command(
            task_id,
            CommandRequest::new(OwnerCommand::Resume, auto_resume_key(generation))
                .expecting_generation(generation)
                .issued_by(CommandActor::Policy),
        )
    }

    /// The slot-release policy frees the slot of the task running at
    /// `generation`: a `Pause` with [`CommandActor::Policy`], keyed
    /// [`slot_release_key`]`(generation)` and expecting that generation.
    ///
    /// Allowed only while [`TaskRecord::slot_release_due`]; the pause then
    /// goes the owner's way (`Running → PauseRequested`, a safe point, the
    /// compute removed, `Stopped`) and `holds_capacity` is unchanged until
    /// the safe point is acknowledged. A command of the owner that came
    /// first moved the generation or the state, so the policy's is refused
    /// with `StaleGeneration` or `IllegalCommand`. Needs no capacity.
    pub fn release_slot(&self, task_id: &TaskId, generation: u64) -> Result<CommandOutcome> {
        self.command(
            task_id,
            CommandRequest::new(OwnerCommand::Pause, slot_release_key(generation))
                .expecting_generation(generation)
                .issued_by(CommandActor::Policy),
        )
    }

    /// The owner frees the slot of the task running at `generation` before
    /// the wait policy would: an [`OwnerCommand::ReleaseSlot`] keyed
    /// [`owner_slot_release_key`]`(generation)` and expecting that generation.
    ///
    /// Allowed only while [`TaskRecord::slot_release_pending`]; otherwise
    /// `IllegalCommand`. The effect is the policy's pause: `Running →
    /// PauseRequested`, a safe point, `Stopped`. When the policy's pause
    /// came first, this one is refused with `StaleGeneration` or
    /// `IllegalCommand`, and the state does not change.
    pub fn release_slot_now(&self, task_id: &TaskId, generation: u64) -> Result<CommandOutcome> {
        self.command(
            task_id,
            CommandRequest::new(
                OwnerCommand::ReleaseSlot,
                owner_slot_release_key(generation),
            )
            .expecting_generation(generation),
        )
    }

    /// Records the owner's request to assemble the task's environment again
    /// (`task refresh-env`, R14): the controller does it at the task's next
    /// start and reports the result ([`Self::pin_environment`]), which then
    /// records whether it changed.
    ///
    /// Refused as [`TaskRecord::check_environment_refresh`] says
    /// (`StaleGeneration`, `EnvironmentRefreshRefused`), checked under the
    /// task lock, so a command that raced in wins and the record is left as
    /// it was. The generation moves on, so a pending start or a policy
    /// command of the old one is refused as stale and the controller fetches
    /// the spec again. The event names `requested_by`, the server-side owner
    /// reference, never a value from the request.
    ///
    /// The spec loses its environment until then; the request keeps it, so
    /// the refresh event compares the two. A spec the server assembled
    /// becomes a controller spec here
    /// ([`crate::domain::TaskLaunchSpec::into_controller_spec`]): the
    /// controller assembles its environment from then on.
    pub fn request_environment_refresh(
        &self,
        task_id: &TaskId,
        requested_by: OwnerRef,
        expected_generation: Option<u64>,
    ) -> Result<TaskRecord> {
        let (record, ()) = self.mutate(task_id, |record, _now| {
            record.check_environment_refresh(expected_generation)?;
            // R25: old-spec compatibility — remove when every task created
            // before Phase B is archived or refreshed; see
            // docs/follow-ups/2026-12-12-remove-server-assembled-environment.md
            record.launch_spec = record.launch_spec.clone().into_controller_spec();
            // A second request before the controller reported keeps the
            // environment the first one took away: the refresh compares
            // against the one the task last ran with.
            let previous = record.launch_spec.environment.take().or_else(|| {
                record
                    .environment_refresh_requested
                    .take()
                    .and_then(|request| request.previous)
            });
            record.environment_refresh_requested = Some(EnvironmentRefreshRequest {
                requested_by: requested_by.clone(),
                previous,
            });
            record.generation += 1;
            Ok(Mutation::Changed(
                TaskEventKind::EnvironmentRefreshRequested { requested_by },
                (),
            ))
        })?;
        Ok(record)
    }

    /// Pins `environment`, which the lease holder assembled for the task's
    /// controller spec at `generation`, as the task's environment.
    ///
    /// The first report pins it (`EnvironmentAssembled`). After a refresh
    /// request it replaces the pinned one and records
    /// `EnvironmentRefreshed` with the difference, or `EnvironmentUnchanged`
    /// when the identity is the same, and the request is cleared. Without a
    /// request a pinned task keeps its environment: the same one again
    /// changes nothing, another one is refused (`EnvironmentPinned`).
    /// Refused with `InvalidLaunchSpec` for a spec the server assembled or
    /// an environment whose identity does not match its content, and with
    /// `StaleGeneration` once the task moved past `generation`. The digest
    /// of the spec does not cover the environment, so it does not change.
    pub fn pin_environment(
        &self,
        task_id: &TaskId,
        generation: u64,
        environment: ResolvedEnvironment,
    ) -> Result<TaskRecord> {
        if !environment.identity_is_valid() {
            return Err(OrchestrationError::InvalidLaunchSpec(task_id.clone()));
        }
        let (record, ()) = self.mutate(task_id, |record, _now| {
            record.check_generation(generation)?;
            if !record.launch_spec.is_controller_environment() {
                return Err(OrchestrationError::InvalidLaunchSpec(task_id.clone()));
            }
            let identity = environment.identity.clone();
            let pinned = record.launch_spec.environment.as_ref();
            let event = match (pinned, record.environment_refresh_requested.take()) {
                (Some(pinned), _) if pinned.identity == identity => {
                    return Ok(Mutation::Unchanged(()));
                }
                (Some(pinned), _) => {
                    return Err(OrchestrationError::EnvironmentPinned {
                        task_id: task_id.clone(),
                        identity: pinned.identity.clone(),
                    });
                }
                (None, None) => TaskEventKind::EnvironmentAssembled { identity },
                (
                    None,
                    Some(EnvironmentRefreshRequest {
                        requested_by,
                        previous: Some(previous),
                    }),
                ) if previous.identity == identity => TaskEventKind::EnvironmentUnchanged {
                    requested_by,
                    identity,
                },
                (
                    None,
                    Some(EnvironmentRefreshRequest {
                        requested_by,
                        previous: Some(previous),
                    }),
                ) => TaskEventKind::EnvironmentRefreshed {
                    requested_by,
                    old_identity: previous.identity.clone(),
                    new_identity: identity,
                    diff: Box::new(previous.diff(&environment)),
                },
                // A task without an environment before has none to compare.
                (
                    None,
                    Some(EnvironmentRefreshRequest {
                        requested_by,
                        previous: None,
                    }),
                ) => TaskEventKind::EnvironmentRefreshed {
                    requested_by,
                    old_identity: String::new(),
                    new_identity: identity,
                    diff: Box::default(),
                },
            };
            // A controller spec's digest does not cover its environment.
            record.launch_spec.environment = Some(environment);
            Ok(Mutation::Changed(event, ()))
        })?;
        Ok(record)
    }

    /// Ends the slot hold of a `Stopped` task whose deadline passed: the
    /// slot is free from now on. `None` when the task holds no slot that is
    /// due.
    pub fn end_slot_hold(&self, task_id: &TaskId) -> Result<Option<TaskRecord>> {
        let (record, ended) = self.mutate(task_id, |record, now| {
            if !record.slot_hold_expired(now) {
                return Ok(Mutation::Unchanged(false));
            }
            record.slot_hold_until = None;
            Ok(Mutation::Changed(
                TaskEventKind::SlotReleased {
                    reason: SlotReleaseReason::GraceElapsed,
                },
                true,
            ))
        })?;
        Ok(ended.then_some(record))
    }

    /// Plans the slot release of a running task whose last snapshot is in a
    /// state that frees the slot but whose deadline was never set (a task
    /// that was `Provisioning` when the snapshot came, or a record from
    /// before the policy existed). `grace` is the wait for a transient
    /// state. Announces the deadline; `None` when nothing was missing.
    pub fn arm_slot_release(
        &self,
        task_id: &TaskId,
        grace: Duration,
    ) -> Result<Option<TaskRecord>> {
        let (record, armed) = self.mutate(task_id, |record, now| {
            if record.slot_release_due_at.is_some() {
                return Ok(Mutation::Unchanged(false));
            }
            refresh_slot_release_due(record, now, grace);
            match record.slot_release_due_at {
                Some(due_at) => Ok(Mutation::Changed(
                    TaskEventKind::SlotReleaseScheduled { due_at },
                    true,
                )),
                None => Ok(Mutation::Unchanged(false)),
            }
        })?;
        Ok(armed.then_some(record))
    }

    /// Plans the resume of a task whose last runner snapshot reports a wait
    /// for the harness's usage limit and that has no wait yet: at the
    /// reported reset plus `margin`, or `retry` from now when the harness
    /// gave no reset time. The slot is due for release at once. Announces
    /// the wait; `None` when nothing was planned.
    ///
    /// Only a runner that works (`Running`, or `PauseRequested` by a
    /// policy) gets a wait: after the owner's pause, a late snapshot that
    /// still reports the wait does not plan a resume the owner did not ask
    /// for. A snapshot of a runner without an execution, or with a problem,
    /// says nothing of the wait.
    pub fn schedule_usage_wait(
        &self,
        task_id: &TaskId,
        retry: Duration,
        margin: Duration,
    ) -> Result<Option<TaskRecord>> {
        let (record, scheduled) = self.mutate(task_id, |record, now| {
            let reported = record
                .runner
                .as_ref()
                .map(|runner| &runner.snapshot)
                .filter(|snapshot| snapshot.speaks_of_execution())
                .and_then(|snapshot| snapshot.usage_wait.clone());
            let Some(reported) = reported else {
                return Ok(Mutation::Unchanged(false));
            };
            if record.usage_wait.is_some()
                || !matches!(
                    record.runner_state,
                    RunnerState::Running | RunnerState::PauseRequested
                )
                || record.paused_by_owner()
                || record.owner_stop
            {
                return Ok(Mutation::Unchanged(false));
            }
            let resume_at = reported
                .resets_at
                .map_or(now + retry, |resets_at| resets_at + margin);
            record.usage_wait = Some(TaskUsageWait {
                harness: reported.harness.clone(),
                resets_at: reported.resets_at,
                resume_at,
            });
            refresh_slot_release_due(record, now, Duration::zero());
            Ok(Mutation::Changed(
                TaskEventKind::UsageWaitScheduled {
                    harness: reported.harness,
                    resets_at: reported.resets_at,
                    resume_at,
                },
                true,
            ))
        })?;
        Ok(scheduled.then_some(record))
    }

    /// A read of the task's details moves its slot-release deadline to
    /// `read_extension` from now, if the task waits in a transient state
    /// and that is later than the deadline by more than
    /// [`slot_release_extension_threshold`]. Returns whether it moved it,
    /// so frequent reads write the record at most once per threshold.
    pub fn extend_slot_release(&self, task_id: &TaskId, read_extension: Duration) -> Result<bool> {
        let (_, moved) = self.mutate(task_id, |record, now| {
            let Some(due_at) = record.slot_release_waiting() else {
                return Ok(Mutation::Unchanged(false));
            };
            let extended = now + read_extension;
            if extended - due_at <= slot_release_extension_threshold() {
                return Ok(Mutation::Unchanged(false));
            }
            record.slot_release_due_at = Some(extended);
            Ok(Mutation::Changed(
                TaskEventKind::SlotReleaseScheduled { due_at: extended },
                true,
            ))
        })?;
        Ok(moved)
    }

    /// A read of the stopped task's details wants a read-only runner (D63):
    /// leases it until `idle` from now, or moves a lease already there later,
    /// unless that would move it by no more than
    /// [`slot_release_extension_threshold`] (a client that refreshes often
    /// does not write the record each time). Returns the lease in force
    /// afterwards, and whether this call wrote it; `None` for a task that
    /// may not be read this way (running, queued, `Unknown`, archival).
    pub fn lease_reader(
        &self,
        task_id: &TaskId,
        idle: Duration,
    ) -> Result<Option<(ReaderLease, bool)>> {
        let (_, leased) = self.mutate(task_id, |record, now| {
            if !record.reader_may_read() {
                return Ok(Mutation::Unchanged(None));
            }
            let until = now + idle;
            let current = record
                .reader_lease
                .filter(|_| record.reader_lease_active(now));
            if let Some(current) = current {
                if until - current.until <= slot_release_extension_threshold() {
                    return Ok(Mutation::Unchanged(Some((current, false))));
                }
            }
            let lease = ReaderLease {
                since: current.map_or(now, |current| current.since),
                until,
            };
            record.reader_lease = Some(lease);
            Ok(Mutation::Changed(
                TaskEventKind::ReaderLeased { until },
                Some((lease, true)),
            ))
        })?;
        Ok(leased)
    }

    /// Removes the reader lease of a task that has a stale one (see
    /// [`TaskRecord::reader_lease_stale`]). Returns whether it did.
    pub fn end_reader_lease(&self, task_id: &TaskId) -> Result<bool> {
        let (_, ended) = self.mutate(task_id, |record, now| {
            if !record.reader_lease_stale(now) {
                return Ok(Mutation::Unchanged(false));
            }
            record.reader_lease = None;
            Ok(Mutation::Changed(TaskEventKind::ReaderLeaseEnded, true))
        })?;
        Ok(ended)
    }

    /// Publishes [`TaskEventKind::AutoResumeExhausted`] for the task's
    /// exhaustion once: `None` when there is none, or it was announced.
    pub fn announce_exhaustion(&self, task_id: &TaskId) -> Result<Option<TaskRecord>> {
        let (record, announced) = self.mutate(task_id, |record, _| {
            // The loss past the last attempt exhausted the limit.
            let attempts = record.resume.consecutive_losses.saturating_sub(1);
            let Some(exhaustion) = record
                .resume
                .exhausted
                .as_mut()
                .filter(|exhaustion| !exhaustion.announced)
            else {
                return Ok(Mutation::Unchanged(false));
            };
            exhaustion.announced = true;
            Ok(Mutation::Changed(
                TaskEventKind::AutoResumeExhausted {
                    attempts,
                    reason: exhaustion.reason.clone(),
                },
                true,
            ))
        })?;
        Ok(announced.then_some(record))
    }

    /// Acquires the server's lease with a new, higher fencing epoch.
    ///
    /// Granted when no lease exists, the current one expired, or the same
    /// controller asks again (a restarted controller fences its own previous
    /// incarnation). Refused with [`OrchestrationError::LeaseHeld`] while
    /// another controller holds an unexpired lease.
    ///
    /// The first lease of a server starts above every epoch its tasks know
    /// of: a server that kept one lease per backend leaves tasks that
    /// remember those epochs.
    pub fn acquire_lease(&self, controller_id: &str, ttl: Duration) -> Result<BackendLease> {
        let _lock = self.store.lock_lease()?;
        let now = self.clock.now();
        let current = self.store.load_lease()?;
        if let Some(current) = &current {
            if current.controller_id != controller_id && now < current.expires_at {
                return Err(OrchestrationError::LeaseHeld {
                    holder: current.controller_id.clone(),
                    expires_at: current.expires_at,
                });
            }
        }
        let previous = match &current {
            Some(lease) => lease.epoch,
            None => self.store.highest_known_epoch()?,
        };
        let lease = BackendLease {
            record_version: BACKEND_LEASE_VERSION,
            controller_id: controller_id.to_string(),
            epoch: previous + 1,
            acquired_at: now,
            expires_at: now + ttl,
        };
        self.store.save_lease(&lease)?;
        Ok(lease)
    }

    /// Extends the current lease, keeping its epoch.
    ///
    /// Allowed even after expiry as long as nobody took the lease over:
    /// expiry only *permits* a takeover, it does not fence by itself.
    pub fn renew_lease(&self, token: &LeaseToken, ttl: Duration) -> Result<BackendLease> {
        let _lock = self.store.lock_lease()?;
        let mut lease = self.current_lease(token)?;
        lease.expires_at = self.clock.now() + ttl;
        self.store.save_lease(&lease)?;
        Ok(lease)
    }

    /// The server's lease, if one was ever acquired.
    pub fn lease(&self) -> Result<Option<BackendLease>> {
        self.store.load_lease()
    }

    /// Gives the lease up voluntarily (a controller shutting down cleanly),
    /// so another controller may take over at once instead of waiting for
    /// expiry. The epoch stays; the next acquisition increments it, which
    /// fences every report still in flight under this one.
    pub fn release_lease(&self, token: &LeaseToken) -> Result<BackendLease> {
        let _lock = self.store.lock_lease()?;
        let mut lease = self.current_lease(token)?;
        lease.expires_at = lease.expires_at.min(self.clock.now());
        self.store.save_lease(&lease)?;
        Ok(lease)
    }

    /// Ends `controller_id`'s hold on the lease, if it holds it —
    /// the lease half of revoking a controller identity (R37).
    ///
    /// Expiring the lease is enough to fence it: reports under an expired
    /// lease are refused, and the revoked identity can no longer
    /// authenticate to renew it. Returns the lease as it is afterwards, or
    /// `None` when `controller_id` did not hold it.
    pub fn revoke_lease(&self, controller_id: &str) -> Result<Option<BackendLease>> {
        let _lock = self.store.lock_lease()?;
        let Some(mut lease) = self.store.load_lease()? else {
            return Ok(None);
        };
        if lease.controller_id != controller_id {
            return Ok(None);
        }
        lease.expires_at = lease.expires_at.min(self.clock.now());
        self.store.save_lease(&lease)?;
        Ok(Some(lease))
    }

    /// The lease if `controller_id` holds it unexpired.
    pub fn held_lease(&self, controller_id: &str) -> Result<Option<BackendLease>> {
        Ok(self.store.load_lease()?.filter(|lease| {
            lease.controller_id == controller_id && self.clock.now() < lease.expires_at
        }))
    }

    /// Accepts a controller observation.
    ///
    /// Refused unless the lease is the current, unexpired one and
    /// not older than the last accepted report; the desired generation is the
    /// current one; the resource version is not older than the last accepted
    /// one of the same incarnation; and the observation is legal from the
    /// current runner state; `PausedAtSafePoint` additionally needs the runner's
    /// safe-point acknowledgement for the current generation
    /// ([`OrchestrationError::SafePointNotAcknowledged`]). A pure redelivery
    /// is absorbed with `applied: false`.
    ///
    /// A workload loss is remembered with where, when and under which lease
    /// epoch it happened, and counted once the task enters `Interrupted`
    /// (see [`super::resume`]): the report plans the resume policy's next
    /// attempt or gives up, but never replaces the workload itself. `Unknown`
    /// is counted only once a controller confirms the loss.
    pub fn report(&self, report: ControllerReport) -> Result<ReportOutcome> {
        let (task, (applied, cancelled)) = self.mutate(&report.task_id, |record, now| {
            self.valid_lease(&report.lease)?;
            if let Some(last) = record.last_report_epoch {
                if report.lease.epoch < last {
                    return Err(OrchestrationError::StaleLease {
                        controller_id: report.lease.controller_id.clone(),
                        presented: report.lease.epoch,
                        current: Some(last),
                    });
                }
            }
            record.check_generation(report.desired_generation)?;
            check_resource_order(record, &report)?;

            let mut cancelled: Option<CancelledExit> = None;
            let effect = observation_effect(record.runner_state, report.observation);
            let observed = ObservedState {
                observation: report.observation,
                summary: report.summary.clone(),
                resource: report.resource.clone(),
                lease_epoch: report.lease.epoch,
                desired_generation: report.desired_generation,
                observed_at: report.observed_at,
                received_at: now,
            };
            match effect {
                ObservationEffect::Illegal => {
                    return Err(OrchestrationError::IllegalObservation {
                        task_id: record.task_id.clone(),
                        observation: report.observation,
                        runner_state: record.runner_state,
                    })
                }
                ObservationEffect::Unchanged if is_redelivery(record, &observed) => {
                    return Ok(Mutation::Unchanged((false, None)))
                }
                ObservationEffect::Unchanged => {}
                ObservationEffect::Transition(next) => {
                    // Checked here, not only at the protocol edge, so no
                    // writer — an HTTP controller or an in-process adapter —
                    // can remove compute on its own word (KTD2).
                    if report.observation == Observation::PausedAtSafePoint
                        && !safe_point_acknowledged(record)
                    {
                        return Err(OrchestrationError::SafePointNotAcknowledged {
                            task_id: record.task_id.clone(),
                            generation: record.generation,
                        });
                    }
                    // Checked here for the same reason: admission is the
                    // control plane's decision (U10), so no controller —
                    // a stale one, one that never read the commands — can
                    // start a task the scheduler did not give a slot.
                    if report.observation == Observation::StartAccepted
                        && record.reservation.is_none()
                    {
                        return Err(OrchestrationError::NotAdmitted(record.task_id.clone()));
                    }
                    let previous = record.runner_state;
                    // The safe point a lowered limit asked for: the compute
                    // is gone, and the task goes back to the queue on its
                    // own key, with no reservation, as the resume that
                    // starts it again.
                    let next = if next == RunnerState::Stopped && record.limit_stop_accepted {
                        record.limit_stop_accepted = false;
                        record.slot_release_due_at = None;
                        record.slot_hold_until = None;
                        record.reservation = None;
                        record.queue = None;
                        record.generation += 1;
                        record.commands.push(CommandReceipt {
                            idempotency_key: super::resume::limit_requeue_key(record.generation),
                            command: OwnerCommand::Resume,
                            expected_generation: None,
                            accepted_at: now,
                            generation_after: record.generation,
                            runner_state_after: RunnerState::Queued,
                            revision: record.revision + 1,
                            actor: CommandActor::Policy,
                        });
                        self.order_launch(record)?;
                        RunnerState::Queued
                    } else {
                        next
                    };
                    record.runner_state = next;
                    if next != RunnerState::PauseRequested {
                        record.limit_stop_accepted = false;
                    }
                    if next == RunnerState::Stopped {
                        settle_open_stop(record, now);
                        cancelled = settle_after_owner_stop(record, now);
                    }
                    match report.observation {
                        Observation::StartAccepted => record.resources_may_exist = true,
                        Observation::RunnerReady => record.running_since = Some(now),
                        Observation::ResourcesDeleted => {
                            if let Some(tombstone) = &mut record.archive {
                                tombstone.completed_at = Some(now);
                            }
                        }
                        _ => {}
                    }
                    // A confirmation counts the loss remembered when the
                    // task went `Unknown`; only one without such a memory
                    // (from before losses were kept) is taken as new.
                    let new_loss = match report.observation {
                        Observation::WorkloadLost { .. } => true,
                        Observation::LossConfirmed => record.resume.last_loss.is_none(),
                        _ => false,
                    };
                    if new_loss {
                        record.resume.last_loss = Some(WorkloadLoss {
                            from: previous,
                            at: now,
                            lease_epoch: report.lease.epoch,
                            reason: report.summary.detail.clone(),
                            cause: report.summary.cause,
                            termination: report.summary.termination.clone(),
                            runner_problem: current_runner_problem(record),
                        });
                    } else if report.observation == Observation::LossConfirmed {
                        // The loss remembered at `Unknown` could not see the
                        // workload; the confirmation can. Keep how it ended
                        // and the runner's problem before the controller
                        // removes the dead workload (#325).
                        let problem = current_runner_problem(record);
                        if let Some(loss) = record.resume.last_loss.as_mut() {
                            if loss.termination.is_none() {
                                loss.termination = report.summary.termination.clone();
                            }
                            if loss.runner_problem.is_none() {
                                loss.runner_problem = problem;
                            }
                        }
                    }
                    if next == RunnerState::Interrupted {
                        count_loss(record, &self.resume_policy, now);
                    }
                }
            }
            if holds_workload(record.runner_state) && !reports_loss(report.observation) {
                record.workload_epoch = record.workload_epoch.max(Some(report.lease.epoch));
            }
            record.observed = Some(observed);
            record.last_report_epoch = Some(report.lease.epoch);
            Ok(Mutation::Changed(
                TaskEventKind::ControllerReported {
                    observation: report.observation,
                    lease_epoch: report.lease.epoch,
                },
                (true, cancelled),
            ))
        })?;
        self.note_cancelled_exit(&task.task_id, cancelled.as_ref());
        Ok(ReportOutcome { task, applied })
    }

    /// Copies the task's launch spec to its task storage once (R18).
    ///
    /// `Ok(false)` is the reconnect case: the identical spec is already
    /// there, so the caller reconciles the existing runner instead of
    /// bootstrapping a second one. An archival task is never bootstrapped.
    pub fn bootstrap_task_storage(
        &self,
        task_id: &TaskId,
        task_storage: &ExecutionStore,
    ) -> Result<bool> {
        let record = self.store.load_task(task_id)?;
        if record.runner_state.is_archival() {
            return Err(OrchestrationError::IllegalCommand {
                task_id: task_id.clone(),
                command: OwnerCommand::Start,
                runner_state: record.runner_state,
            });
        }
        Ok(task_storage.initialize_task_launch_spec(task_id, &record.launch_spec)?)
    }

    /// Records that a material of the task changed (U9): one event carrying
    /// the material id and counts, nothing of its content.
    ///
    /// Desired state is untouched; the event exists so clients following
    /// the stream learn that the task's materials changed and re-read them.
    pub fn record_material_change(
        &self,
        task_id: &TaskId,
        material_id: &str,
        change: MaterialChange,
        files: u32,
        total_bytes: u64,
    ) -> Result<TaskRecord> {
        let (record, ()) = self.mutate(task_id, |_, _| {
            Ok(Mutation::Changed(
                TaskEventKind::MaterialChanged {
                    material_id: material_id.to_string(),
                    change,
                    files,
                    total_bytes,
                },
                (),
            ))
        })?;
        Ok(record)
    }

    /// Startup repair of the orchestration directory.
    ///
    /// Removes orphaned temporary files and appends any event a record
    /// committed but a crash kept out of the log. Nothing else is judged:
    /// unlike local recovery, a remote task's runner state changes only through
    /// controller reconciliation, never because this process restarted.
    ///
    /// The material store (U9) is repaired here too, so the one startup
    /// recovery the daemon runs covers it: interrupted uploads are dropped
    /// and an archived task's materials removed. A failure there is logged
    /// rather than returned — it must not keep task records unrepaired.
    pub fn recover(&self) -> Result<OrchestrationRecovery> {
        let removed_temp_files = self.store.cleanup_orphaned_temp_files()?;
        let mut republished_events = Vec::new();
        let mut adopted_losses = Vec::new();
        let mut pruned_event_logs = Vec::new();
        let mut converted_records = Vec::new();
        let mut unconverted_records = Vec::new();
        let mut redeclared_gates = Vec::new();
        let mut server_assembled_tasks = 0;
        // Nothing will run an archived record this build cannot read: it
        // goes into the archive as it is, so no scan of the active tasks
        // opens it again. A read of the archive leaves it out.
        let mut archived_moves = self.store.move_unreadable_archives()?;
        for task_id in self.store.list_task_ids()? {
            let _lock = self.store.lock_task(&task_id)?;
            let mut record = self.store.load_task(&task_id)?;
            // A record of an earlier version moves its timeline into the
            // files of its own. A failure leaves it readable as it is.
            if record.record_version < TASK_RECORD_VERSION {
                match self.store.save_task(&mut record, TimelineWrite::Keep) {
                    Ok(()) => converted_records.push(task_id.clone()),
                    Err(error) => {
                        tracing::warn!(
                            task_id = %task_id,
                            %error,
                            "recovery: cannot convert the task record to the current version; skipped"
                        );
                        unconverted_records.push(task_id.clone());
                        record = self.store.load_task(&task_id)?;
                    }
                }
            }
            if self.store.publish_last_event(&record)? {
                republished_events.push((task_id.clone(), record.revision));
            }
            // A task archived before the log was cut keeps its old events
            // until now. A failure leaves them for the next start.
            match self.store.prune_archived_log(&record) {
                Ok(0) => {}
                Ok(removed) => pruned_event_logs.push((task_id.clone(), removed)),
                Err(error) => tracing::warn!(
                    task_id = %task_id,
                    %error,
                    "recovery: cannot delete the old events of an archived task; skipped"
                ),
            }
            // One task's unreadable history must not cost every other task
            // its material cleanup: it is skipped, and
            // adopted at a later start once readable.
            // A gate stored before the control plane derived it from the
            // pinned workflow takes the declared queue now, before any of
            // its scripts runs again.
            if redeclare_gates(&mut record) {
                match self.store.save_task(&mut record, TimelineWrite::Keep) {
                    Ok(()) => redeclared_gates.push(task_id.clone()),
                    Err(error) => tracing::warn!(
                        task_id = %task_id,
                        %error,
                        "recovery: cannot store the gates the workflow declares; skipped"
                    ),
                }
            }
            // R25: old-spec compatibility — remove with the field.
            if record.archive.is_none()
                && !record.runner_state.is_archival()
                && !record.launch_spec.is_controller_environment()
            {
                server_assembled_tasks += 1;
            }
            match self.adopt_loss(&mut record) {
                Ok(true) => adopted_losses.push(task_id),
                Ok(false) => {}
                Err(error) => tracing::warn!(
                    task_id = %task_id,
                    %error,
                    "recovery: cannot adopt the task's workload loss; skipped"
                ),
            }
        }
        archived_moves.extend(self.store.finish_archive_moves()?);
        // Without its header a task is read from its record.
        let written_headers = self.repair_archive_headers().unwrap_or_else(|error| {
            tracing::warn!(%error, "recovery: cannot write the headers of archived tasks; skipped");
            Vec::new()
        });
        let materials = crate::materials::MaterialStore::new(
            self.store.paths(),
            crate::materials::MaterialLimits::default(),
        );
        let removed_material_leftovers = materials
            .recover(|task_id| match self.store.load_task(task_id) {
                Ok(record) => record.runner_state.is_archival(),
                // Materials of a task that does not exist belong to nobody.
                Err(OrchestrationError::TaskNotFound(_)) => true,
                // An unreadable record is no proof of archival: keep them.
                Err(_) => false,
            })
            .unwrap_or_else(|error| {
                tracing::warn!(%error, "material store recovery failed");
                Vec::new()
            });
        Ok(OrchestrationRecovery {
            removed_temp_files,
            republished_events,
            removed_material_leftovers,
            adopted_losses,
            pruned_event_logs,
            archived_moves,
            written_headers,
            converted_records,
            unconverted_records,
            redeclared_gates,
            server_assembled_tasks,
        })
    }

    /// Writes the header of every archived task that has no current one or is
    /// marked as pending, and removes the marks. Returns the tasks whose
    /// header it wrote.
    ///
    /// An archive index says that an older server may have written since the
    /// headers: it leaves neither a header nor a mark. Then, and only then,
    /// the record of every other task is read too, and a header of another
    /// revision is written again.
    ///
    /// Deletes the archive index of an older server at the end, unless a
    /// header failed: the next start then tries again. A record this build
    /// cannot read gets no header and is no failure.
    fn repair_archive_headers(&self) -> Result<Vec<TaskId>> {
        let current = archive_headers::read_all(self.store.paths())?;
        let mut pending = self.store.pending_archive_writes()?;
        let older_server_wrote = self.store.has_old_index_file();
        let mut headers = Vec::new();
        let mut failed = false;
        for task_id in self.store.archived_task_ids()? {
            let usable = current
                .get(&task_id)
                .filter(|_| !pending.contains(&task_id))
                .map(|header| header.revision);
            if usable.is_some() && !older_server_wrote {
                continue;
            }
            let made = self.stored_archive_header(&task_id, usable);
            if usable.is_some() && !matches!(made, Ok(None)) {
                // Until its new header is written, the task is listed from
                // its record.
                match self.store.mark_archive_write(&task_id) {
                    Ok(()) => drop(pending.insert(task_id.clone())),
                    Err(error) => {
                        failed = true;
                        tracing::warn!(
                            task_id = %task_id,
                            %error,
                            "recovery: cannot mark the old header of an archived task; skipped"
                        );
                    }
                }
            }
            match made {
                Ok(header) => headers.extend(header),
                Err(error) => {
                    failed = true;
                    tracing::warn!(
                        task_id = %task_id,
                        %error,
                        "recovery: cannot make the header of an archived task; skipped"
                    );
                }
            }
        }
        archive_headers::append(self.store.paths(), &headers)?;
        for header in &headers {
            if !pending.contains(&header.task_id) {
                continue;
            }
            if let Err(error) = self
                .store
                .finish_header_repair(&header.task_id, header.revision)
            {
                failed = true;
                tracing::warn!(
                    task_id = %header.task_id,
                    %error,
                    "recovery: cannot remove the mark of an archived task; skipped"
                );
            }
        }
        if !failed {
            if let Err(error) = self.store.delete_old_index_files() {
                tracing::warn!(%error, "recovery: cannot delete the old archive index; skipped");
            }
        }
        Ok(headers.into_iter().map(|header| header.task_id).collect())
    }

    /// The header of the stored record of `task_id`; `None` when this build
    /// cannot read the record, or when the record is still of the revision
    /// `known`.
    fn stored_archive_header(
        &self,
        task_id: &TaskId,
        known: Option<u64>,
    ) -> ProtocolResult<Option<ArchiveHeader>> {
        match self.store.lock_archived_task(task_id)? {
            Some((_lock, record)) if known != Some(record.revision) => {
                self.archive_header(&record).map(Some)
            }
            _ => Ok(None),
        }
    }

    /// The header of the archived task of `record`. Call under the task's
    /// lock.
    fn archive_header(&self, record: &TaskRecord) -> ProtocolResult<ArchiveHeader> {
        Ok(ArchiveHeader {
            version: ARCHIVE_HEADER_VERSION,
            task_id: record.task_id.clone(),
            owner: record.owner.clone(),
            revision: record.revision,
            position_key: record.position_key,
            archived_at: archived_at(record),
            summary: archived_summary(self, record)?,
        })
    }

    /// Writes what the archive keeps of the committed `record` of an
    /// `Archived` task, and moves the task there unless it is `in_archive`.
    fn complete_archive(&self, record: &TaskRecord, in_archive: bool) -> Result<()> {
        let header = self
            .archive_header(record)
            .inspect_err(|error| {
                tracing::warn!(
                    task_id = %record.task_id,
                    %error,
                    "cannot make the header of an archived task; the next start does"
                );
            })
            .ok();
        if in_archive {
            self.store.finish_archive_write(record, header.as_ref())
        } else {
            self.store.move_to_archive(record, header.as_ref())
        }
    }

    /// Gives a task interrupted (or unknown) before losses were remembered
    /// the loss its event log shows, counted as a fresh one, so the resume
    /// policy resumes it — unless it was lost while pausing. Call under the
    /// task's lock. It announces nothing: the record's
    /// runner state does not change, and clients' next read shows the state.
    fn adopt_loss(&self, record: &mut TaskRecord) -> Result<bool> {
        let lost = matches!(
            record.runner_state,
            RunnerState::Interrupted | RunnerState::Unknown
        );
        if !lost || record.resume.last_loss.is_some() {
            return Ok(false);
        }
        let events = self.store.events_since(&record.task_id, 0)?;
        record.resume.last_loss = Some(loss_from_history(record, &events));
        if record.runner_state == RunnerState::Interrupted {
            count_loss(record, &self.resume_policy, self.clock.now());
        }
        self.store.save_task(record, TimelineWrite::Keep)?;
        Ok(true)
    }

    /// A command ordered a new launch: no runner of it was ready yet, and
    /// it is ordered under the current lease epoch.
    fn order_launch(&self, record: &mut TaskRecord) -> Result<()> {
        record.running_since = None;
        if let Some(lease) = self.store.load_lease()? {
            record.workload_epoch = record.workload_epoch.max(Some(lease.epoch));
        }
        Ok(())
    }

    /// The serialized read-modify-write of one task.
    pub(crate) fn mutate<T>(
        &self,
        task_id: &TaskId,
        operation: impl FnOnce(&mut TaskRecord, DateTime<Utc>) -> Result<Mutation<T>>,
    ) -> Result<(TaskRecord, T)> {
        self.mutate_with(task_id, TimelineWrite::Keep, operation)
    }

    /// [`Self::mutate`], with what a changed record does with the files of
    /// the task's timeline: a runner report writes its timeline with the
    /// record.
    pub(crate) fn mutate_with<T>(
        &self,
        task_id: &TaskId,
        timeline: TimelineWrite<'_>,
        operation: impl FnOnce(&mut TaskRecord, DateTime<Utc>) -> Result<Mutation<T>>,
    ) -> Result<(TaskRecord, T)> {
        // Checked before locking so a typo never leaves an empty task
        // directory behind.
        if !self.store.task_exists(task_id)? {
            return Err(OrchestrationError::TaskNotFound(task_id.clone()));
        }
        let _lock = self.store.lock_task(task_id)?;
        let mut record = self.store.load_task(task_id)?;
        let in_archive = self.store.is_in_archive(task_id);
        // A record of an older version is converted first, under the same
        // lock, so a mutation only meets the current layout.
        if record.record_version < TASK_RECORD_VERSION {
            self.store.save_task(&mut record, TimelineWrite::Keep)?;
        }
        // Repair an interrupted publish first, so the log never skips a
        // revision once a newer one is appended.
        self.store.publish_last_event(&record)?;

        let now = self.clock.now();
        match operation(&mut record, now)? {
            Mutation::Unchanged(value) => Ok((record, value)),
            Mutation::Changed(kind, value) => {
                // A reservation and a queue verdict mean something only
                // while queued: once the task leaves `Queued` its runner state
                // holds (or releases) the slot by itself (U10).
                if record.runner_state != RunnerState::Queued {
                    record.reservation = None;
                    record.queue = None;
                }
                record.revision += 1;
                record.last_event = TaskEvent {
                    sequence: record.revision,
                    task_id: record.task_id.clone(),
                    at: now,
                    runner_state: record.runner_state,
                    generation: record.generation,
                    kind,
                };
                if in_archive {
                    self.store.mark_archive_write(task_id)?;
                }
                self.store.save_task(&mut record, timeline)?;
                self.store.publish_last_event(&record)?;
                // The record is committed, so a failure here costs nothing
                // but disk space: the next start deletes the events again.
                if let Err(error) = self.store.prune_archived_log(&record) {
                    tracing::warn!(
                        task_id = %record.task_id,
                        %error,
                        "cannot delete the old events of an archived task"
                    );
                }
                // Nor does one of the archive: the next start completes it.
                if in_archive || record.runner_state == RunnerState::Archived {
                    if let Err(error) = self.complete_archive(&record, in_archive) {
                        tracing::warn!(
                            task_id = %record.task_id,
                            %error,
                            "cannot complete the archive of a task; the next start does"
                        );
                    }
                }
                Ok((record, value))
            }
        }
    }

    /// The current lease if `token` is it; otherwise fenced.
    fn current_lease(&self, token: &LeaseToken) -> Result<BackendLease> {
        let current = self.store.load_lease()?;
        match current {
            Some(lease)
                if lease.epoch == token.epoch && lease.controller_id == token.controller_id =>
            {
                Ok(lease)
            }
            other => Err(OrchestrationError::StaleLease {
                controller_id: token.controller_id.clone(),
                presented: token.epoch,
                current: other.map(|lease| lease.epoch),
            }),
        }
    }

    /// [`Self::current_lease`], additionally refusing an expired one.
    ///
    /// Called under the task lock but without the lease lock: the lease
    /// file is replaced atomically and its epoch only grows, so a report
    /// validated just before a takeover is ordered before it, and every
    /// report validated after it is fenced. `last_report_epoch` then keeps the
    /// older epoch out of this task for good once the new controller reported.
    fn valid_lease(&self, token: &LeaseToken) -> Result<BackendLease> {
        let lease = self.current_lease(token)?;
        if self.clock.now() >= lease.expires_at {
            return Err(OrchestrationError::LeaseExpired {
                epoch: lease.epoch,
                expires_at: lease.expires_at,
            });
        }
        Ok(lease)
    }
}

/// Sets or clears the slot-release deadline from the runner state and the
/// last snapshot (D62). Only a `Running` task has one:
///
/// * a final execution state, or a wait for the usage limit, makes it due
///   now (or keeps an earlier one);
/// * a transient one plans `now + grace`, unless a deadline exists already,
///   so repeated snapshots of the same wait do not push it back;
/// * anything else clears it.
pub(crate) fn refresh_slot_release_due(
    record: &mut TaskRecord,
    now: DateTime<Utc>,
    grace: Duration,
) {
    let class = record.slot_release_class();
    record.slot_release_due_at = match (record.runner_state, class) {
        (RunnerState::Running, Some(SlotReleaseClass::Final | SlotReleaseClass::UsageWait)) => {
            Some(
                record
                    .slot_release_due_at
                    .map_or(now, |due_at| due_at.min(now)),
            )
        }
        (RunnerState::Running, Some(SlotReleaseClass::Transient)) => {
            record.slot_release_due_at.or(Some(now + grace))
        }
        _ => None,
    };
}

/// A command takes the task out of `Interrupted`/`Unknown`: the planned
/// attempt is used up either way, and the owner's decision forgets the
/// losses altogether (R6).
fn leave_loss(record: &mut TaskRecord, actor: CommandActor) {
    match actor {
        CommandActor::Owner => record.resume = ResumeState::default(),
        CommandActor::Policy => record.resume.next_attempt_at = None,
    }
}

/// Whether a task in `runner_state` has (or is getting) a workload.
fn holds_workload(runner_state: RunnerState) -> bool {
    matches!(
        runner_state,
        RunnerState::Provisioning | RunnerState::Running | RunnerState::PauseRequested
    )
}

/// Whether `observation` says the workload was lost.
fn reports_loss(observation: Observation) -> bool {
    matches!(
        observation,
        Observation::WorkloadLost { .. } | Observation::LossConfirmed
    )
}

/// Sets the archive tombstone; completes at once when nothing was created.
/// `previous` is the runner state the task is archived from; `forced` marks
/// an owner's forced archive.
fn archive(
    record: &mut TaskRecord,
    previous: RunnerState,
    steps: Option<&Timeline>,
    idempotency_key: &str,
    forced: bool,
    now: DateTime<Utc>,
) {
    let never_created = !record.resources_may_exist;
    record.archive = Some(ArchiveTombstone {
        idempotency_key: idempotency_key.to_string(),
        generation: record.generation,
        requested_at: now,
        completed_at: never_created.then_some(now),
        resources_never_created: never_created,
        forced,
    });
    // Frozen with the tombstone, so no later report reaches it (R8).
    if record.archived_run.is_none() {
        record.archived_run = record.runner.as_ref().map(|runner| ArchivedRun {
            timeline: steps.map(archived_timeline),
            workspaces: runner.snapshot.workspaces.clone(),
        });
    }
    // Frozen the same way: a task that ended before the outcome was kept,
    // or never reached a terminal state, gets one now.
    if record.outcome.is_none() {
        record.outcome = Some(TaskOutcome::at_archive(record, previous));
    }
    if never_created {
        record.runner_state = RunnerState::Archived;
    }
}

/// Whether a stored record was created from exactly this request.
fn same_creation(record: &TaskRecord, request: &NewTask) -> bool {
    record.launch_spec == request.launch_spec && record.owner == request.owner
}

/// Whether the stored record was created from a request with the same
/// digest — a retry of the identical owner request, which must return the
/// task even if the configuration it once resolved against changed since.
fn same_request(record: &TaskRecord, request: &NewTask) -> bool {
    record.owner == request.owner
        && record.request_digest.is_some()
        && record.request_digest == request.request_digest
}

/// Whether the runner acknowledged a safe point for the task's current
/// desired generation — the only permission to complete a pause.
pub(crate) fn safe_point_acknowledged(record: &TaskRecord) -> bool {
    record
        .runner
        .as_ref()
        .is_some_and(|runner| runner.safe_point_generation == Some(record.generation))
}

/// Refuses a report about an older version of the same resource incarnation.
fn check_resource_order(record: &TaskRecord, report: &ControllerReport) -> Result<()> {
    let previous = record
        .observed
        .as_ref()
        .and_then(|observed| observed.resource.as_ref());
    if let (Some(previous), Some(incoming)) = (previous, report.resource.as_ref()) {
        if previous.uid == incoming.uid
            && incoming.resource_generation < previous.resource_generation
        {
            return Err(OrchestrationError::StaleObservation {
                task_id: record.task_id.clone(),
                uid: incoming.uid.clone(),
                accepted: previous.resource_generation,
                presented: incoming.resource_generation,
            });
        }
    }
    Ok(())
}

/// A report that repeats the last accepted observation in every respect but
/// its timestamps (at-least-once delivery) changes nothing.
fn is_redelivery(record: &TaskRecord, incoming: &ObservedState) -> bool {
    record.observed.as_ref().is_some_and(|previous| {
        previous.observation == incoming.observation
            && previous.summary == incoming.summary
            && previous.resource == incoming.resource
            && previous.lease_epoch == incoming.lease_epoch
            && previous.desired_generation == incoming.desired_generation
    })
}

/// The problem the runner of the task's current generation reported last,
/// if any: what the loss of its workload most likely comes from (#325). A
/// problem of an older incarnation says nothing about this one.
pub(crate) fn current_runner_problem(
    record: &TaskRecord,
) -> Option<narsor_protocol::controller::RunnerProblem> {
    record
        .runner
        .as_ref()
        .filter(|runner| runner.launch_generation == record.generation)
        .and_then(|runner| runner.snapshot.problem.clone())
}
