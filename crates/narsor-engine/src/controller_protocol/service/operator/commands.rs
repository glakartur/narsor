//! Operator commands (interrupt, transition, restart, conductor chat) for a
//! running task.

use crate::controller_protocol::error::{ProtocolError, ProtocolResult};
use crate::controller_protocol::service::tasks::step_kind;
use crate::controller_protocol::service::ProtocolService;
use crate::controller_protocol::wire::*;
use crate::domain::LaunchDefinitionError;
use crate::engine::{plan_operator_transition, EngineError};
use crate::orchestration::{
    CommandActor, CommandRequest, OperatorCommand, OperatorCommandRequest, OwnerRef, RunnerState,
    TaskRecord, RETIRED_CONDUCTOR_HARNESS,
};
use narsor_protocol::controller::MAIN_THREAD_ID;
use narsor_protocol::launch::unrunnable_launch_spec_version;

impl ProtocolService {
    /// Queues an operator command (interrupt, transition, restart) for the
    /// runner of a running task.
    ///
    /// Refused at once, with the reason and nothing written, when the task
    /// is not running, its runner is gone or silent, the generation moved
    /// on, or the command can be seen to be illegal from the runner's last
    /// snapshot (an override without a reason or out of a state that does
    /// not allow one, a target no declared transition leads to).
    /// The runner checks the same again under the Engine's own claim, on
    /// what it then finds: this early refusal only spares the owner a
    /// round trip.
    pub fn submit_operator_command(
        &self,
        owner: &OwnerRef,
        task_id: &str,
        request: SubmitOperatorCommandRequest,
    ) -> ProtocolResult<SubmitOperatorCommandResponse> {
        let record = self.owned_task(owner, task_id)?;
        if request.idempotency_key.trim().is_empty() {
            return Err(ProtocolError::bad_request(
                "missing_idempotency_key",
                "an operator command needs an idempotency key",
            ));
        }
        crate::controller_protocol::service::tasks::refuse_reserved_key(&request.idempotency_key)?;
        let is_retry = record
            .operator_commands
            .iter()
            .any(|queued| queued.idempotency_key == request.idempotency_key);
        if !is_retry {
            self.check_operator_command(&record, &request.command)?;
            if let Some(action) = operator_action(&request.command) {
                self.require_available(&record, action, request.expected_generation)?;
            }
        }
        // A stop is a pause first, then the cut: in this order, so that a
        // runner lost while cutting counts as lost from `PauseRequested`
        // (nothing resumes it by itself), not as a lost task.
        let is_stop = matches!(request.command, OperatorCommand::StopStep);
        let mut expected_generation = request.expected_generation;
        let mut paused_for_stop = false;
        // A step chosen for a failed step whose runner waits: the task stops
        // at a safe point first, keeping its slot, and the step waits for
        // the next launch, which the safe point resumes (#324).
        if !is_retry
            && matches!(request.command, OperatorCommand::SelectStep { .. })
            && record.failed_step_waits()
        {
            self.stop_before_change(&record, &request.idempotency_key, expected_generation)?;
            expected_generation = None;
        }
        if is_stop && record.runner_state == RunnerState::Running {
            self.control.command_with_capacity_from(
                &record.task_id,
                CommandRequest {
                    command: crate::orchestration::OwnerCommand::Pause,
                    idempotency_key: crate::orchestration::stop_pause_key(&request.idempotency_key),
                    expected_generation,
                    actor: CommandActor::Owner,
                    force: false,
                },
                || self.scheduling_policy(),
            )?;
            self.notify(&record.task_id);
            // The pause moved the generation the owner saw.
            expected_generation = None;
            paused_for_stop = true;
        }
        let queued = self.control.queue_operator_command(
            &record.task_id,
            OperatorCommandRequest {
                command: request.command.clone(),
                idempotency_key: request.idempotency_key,
                expected_generation,
                requested_by: owner.clone(),
            },
        );
        if is_stop {
            // Whatever became of the cut, the stop holds the gate: its
            // scripts end now, and the worker waits for their end.
            self.end_runs_of_stopped_task(&record.task_id);
        }
        let outcome = match queued {
            Ok(outcome) => outcome,
            // The runner reached its safe point between the two writes: the
            // task is stopped, which is what the owner asked for.
            Err(crate::orchestration::OrchestrationError::OperatorCommandRefused { .. })
                if paused_for_stop
                    && self.control.task(&record.task_id)?.runner_state == RunnerState::Stopped =>
            {
                let now = self.control.now();
                return Ok(SubmitOperatorCommandResponse {
                    command: OperatorCommandView {
                        command_id: "stopped-before-the-cut".to_string(),
                        command: request.command,
                        status: narsor_protocol::controller::OperatorCommandStatus::Applied,
                        submitted_at: now,
                        updated_at: now,
                        detail: Some(crate::orchestration::STOPPED_BEFORE_THE_CUT.to_string()),
                    },
                    replayed: false,
                });
            }
            Err(error) => return Err(error.into()),
        };
        if !outcome.replayed {
            self.notify(&record.task_id);
            if !is_stop {
                // A command that leaves a gate with exit scripts holds its
                // exit: they are due now.
                self.wake_observer_claims();
            }
        }
        // A stop never sets the task going, however often it is sent.
        if !is_stop && !outcome.command.status.is_settled() {
            self.resume_for_work(&record, &outcome.command.idempotency_key)?;
        }
        Ok(SubmitOperatorCommandResponse {
            command: OperatorCommandView::from(&outcome.command),
            replayed: outcome.replayed,
        })
    }

    /// The owner's pause that stops a task whose step failed before a change
    /// of its step or its environment applies, under a key of the change's
    /// own ([`crate::orchestration::implicit_stop_key`]): a retry pauses once.
    /// It keeps the slot until the wait for the owner would end, as the
    /// owner's pause does.
    pub(crate) fn stop_before_change(
        &self,
        record: &TaskRecord,
        change_key: &str,
        expected_generation: Option<u64>,
    ) -> ProtocolResult<()> {
        self.control.command_with_capacity_from(
            &record.task_id,
            CommandRequest {
                command: crate::orchestration::OwnerCommand::Pause,
                idempotency_key: crate::orchestration::implicit_stop_key(change_key),
                expected_generation,
                actor: CommandActor::Owner,
                force: false,
            },
            || self.scheduling_policy(),
        )?;
        self.notify(&record.task_id);
        Ok(())
    }

    /// What the control plane can tell about `command` without the runner.
    fn check_operator_command(
        &self,
        record: &TaskRecord,
        command: &OperatorCommand,
    ) -> ProtocolResult<()> {
        if matches!(command, OperatorCommand::SetConductorHarness { .. }) {
            return Err(ProtocolError::bad_request(
                "unsupported_command",
                RETIRED_CONDUCTOR_HARNESS,
            ));
        }
        // A transition or a step choice runs the workflow on: a task this
        // build does not run is refused before its snapshot is checked.
        if matches!(
            command,
            OperatorCommand::Transition { .. } | OperatorCommand::SelectStep { .. }
        ) {
            refuse_unrunnable(record)?;
        }
        if let Some(reason) = record.operator_command_refusal(command) {
            return Err(ProtocolError::conflict("operator_command_refused", reason));
        }
        let runner = record.runner.as_ref().ok_or(ProtocolError::NotFound)?;
        // A paused or resumed task has no live runner to be silent: its
        // command waits for the next start.
        let live = record.runner_state == RunnerState::Running
            && record.awaited_launch_generation().is_none();
        if live && self.runner_freshness(record, runner, self.control.now())? == Freshness::Stale {
            return Err(ProtocolError::conflict(
                "operator_command_refused",
                "the task's runner has not been heard from lately; the command would wait for \
                 a runner that may be gone",
            ));
        }
        if let OperatorCommand::Transition {
            target,
            forced,
            reason,
        } = command
        {
            if target.trim().is_empty() {
                return Err(ProtocolError::bad_request(
                    "missing_target",
                    "a transition needs a target state",
                ));
            }
            if *forced
                && reason
                    .as_deref()
                    .is_none_or(|reason| reason.trim().is_empty())
            {
                return Err(ProtocolError::bad_request(
                    "override_reason_required",
                    "an override needs a reason; it is recorded in the task's audit trail",
                ));
            }
            check_override_state(record, *forced)?;
            self.check_transition_legal(record, target, *forced)?;
        }
        if let OperatorCommand::SelectStep { target, note } = command {
            check_step_choice(record, target, note.as_deref())?;
        }
        check_conductor_command(command)
    }

    /// Checks a transition against the workflow snapshot and the state the
    /// runner last reported; silent when the runner has reported no state
    /// yet — it decides then.
    fn check_transition_legal(
        &self,
        record: &TaskRecord,
        target: &str,
        forced: bool,
    ) -> ProtocolResult<()> {
        let Some(current) = record
            .runner
            .as_ref()
            .and_then(|runner| runner.snapshot.execution_cursor.current_state.as_deref())
        else {
            return Ok(());
        };
        let definition = match record.launch_spec.definition() {
            Ok(definition) => definition,
            // Bookkeeping-only spec: there is nothing to check against.
            Err(LaunchDefinitionError::Missing(_)) => return Ok(()),
            Err(error) => {
                return Err(ProtocolError::Internal(format!(
                    "the task's workflow snapshot is unusable: {error}"
                )))
            }
        };
        let Some(state) = definition.states.get(current) else {
            return Ok(());
        };
        plan_operator_transition(&definition, state, target, forced)
            .map(|_| ())
            .map_err(|error| match error {
                EngineError::InvalidTransition { message } => {
                    let code = if forced {
                        "override_not_allowed"
                    } else {
                        "illegal_transition"
                    };
                    ProtocolError::bad_request(code, message)
                }
                other => ProtocolError::Internal(other.to_string()),
            })
    }
}

/// Refuses a command that would run `record` when this build does not run
/// its launch spec version: the task's history still reads, but it is
/// archived and created again.
pub(crate) fn refuse_unrunnable(record: &TaskRecord) -> ProtocolResult<()> {
    match unrunnable_launch_spec_version(u64::from(record.launch_spec.version)) {
        Some(problem) => Err(ProtocolError::bad_request("task_unrunnable", problem)),
        None => Ok(()),
    }
}

/// Refuses an override for a stopped task: it leaves by a declared exit,
/// or changes its step ([`OperatorCommand::SelectStep`]). The offer drops the
/// override for it too ([`super::super::tasks::manual_transitions`]).
pub(crate) fn check_override_state(record: &TaskRecord, forced: bool) -> ProtocolResult<()> {
    if forced && record.runner_state == RunnerState::Stopped {
        return Err(ProtocolError::bad_request(
            "override_not_allowed",
            "a stopped task changes its step with SelectStep; an override needs a running task",
        ));
    }
    Ok(())
}

/// Most characters of one chat message to the conductor: the text is kept
/// in the task's event stream, which is not the place for a document.
const MAX_CHAT_CHARS: usize = 4_000;

/// The action of the offer an operator command is, if it is one of them: the
/// conductor's commands are not.
fn operator_action(command: &OperatorCommand) -> Option<TaskActionId> {
    match command {
        OperatorCommand::Interrupt => Some(TaskActionId::Interrupt),
        OperatorCommand::StopStep => Some(TaskActionId::Stop),
        OperatorCommand::SelectStep { .. } => Some(TaskActionId::SelectStep),
        OperatorCommand::Transition { .. } => Some(TaskActionId::Transition),
        _ => None,
    }
}

/// The longest chat thread id a client may name.
const MAX_THREAD_ID_CHARS: usize = 64;

/// Whether `thread_id` can name a chat thread: the runner writes it into
/// its thread list and every entry of the thread, so only a short id of
/// ASCII letters, digits, `-` and `_` is taken.
fn is_thread_id(thread_id: &str) -> bool {
    (1..=MAX_THREAD_ID_CHARS).contains(&thread_id.len())
        && thread_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

/// Refuses a chat thread id a client names, to write to or to read, when
/// the runner would not take it.
pub(crate) fn check_thread_id(thread_id: &str) -> ProtocolResult<()> {
    if is_thread_id(thread_id) {
        return Ok(());
    }
    Err(ProtocolError::bad_request(
        "invalid_thread_id",
        format!("a chat thread id is 1 to {MAX_THREAD_ID_CHARS} letters, digits, '-' or '_'"),
    ))
}

/// What can be said about a conductor command without the runner: that it
/// names what it needs.
pub(crate) fn check_conductor_command(command: &OperatorCommand) -> ProtocolResult<()> {
    let blank = |text: &str| text.trim().is_empty();
    match command {
        OperatorCommand::ConductorChat { text, .. } if blank(text) => Err(
            ProtocolError::bad_request("empty_message", "a chat message cannot be empty"),
        ),
        OperatorCommand::ConductorChat { text, .. } if text.chars().count() > MAX_CHAT_CHARS => {
            Err(ProtocolError::bad_request(
                "message_too_long",
                format!("a chat message holds at most {MAX_CHAT_CHARS} characters"),
            ))
        }
        OperatorCommand::ConductorChat {
            thread_id: Some(thread_id),
            ..
        } if !is_thread_id(thread_id) => check_thread_id(thread_id),
        OperatorCommand::ConductorChat {
            thread_id: Some(thread_id),
            new_thread: true,
            ..
        } if thread_id == MAIN_THREAD_ID => Err(ProtocolError::bad_request(
            "invalid_thread_id",
            format!("a new chat thread cannot be called '{MAIN_THREAD_ID}'"),
        )),
        OperatorCommand::ConfirmProposal { proposal_id }
        | OperatorCommand::RejectProposal { proposal_id }
            if blank(proposal_id) =>
        {
            Err(ProtocolError::bad_request(
                "missing_proposal",
                "a proposal command needs the proposal's id",
            ))
        }
        OperatorCommand::UndoDecision { decision_id } if blank(decision_id) => {
            Err(ProtocolError::bad_request(
                "missing_decision",
                "undoing a decision needs the decision's id",
            ))
        }
        _ => Ok(()),
    }
}

/// Checks the step an owner chose, and the comment for its agent, against
/// the workflow snapshot: the step exists, and a comment goes only to a step
/// that runs an agent — no attempt of any other could take it. Silent when
/// the task has no snapshot to check against.
pub(crate) fn check_step_choice(
    record: &TaskRecord,
    target: &str,
    note: Option<&str>,
) -> ProtocolResult<()> {
    if target.trim().is_empty() {
        return Err(ProtocolError::bad_request(
            "missing_target",
            "a step choice needs a step",
        ));
    }
    let commented = note.is_some_and(|note| !note.trim().is_empty());
    match record.launch_spec.definition() {
        Ok(definition) => match definition.states.get(target) {
            None => Err(ProtocolError::bad_request(
                "unknown_step",
                format!("the workflow has no step '{target}'"),
            )),
            Some(state) if commented && !step_kind(state).runs_agent() => {
                Err(ProtocolError::bad_request(
                    "note_not_allowed",
                    format!("step '{target}' runs no agent, so it cannot take a comment"),
                ))
            }
            Some(_) => Ok(()),
        },
        Err(LaunchDefinitionError::Missing(_)) => Ok(()),
        Err(error) => Err(ProtocolError::Internal(format!(
            "the task's workflow snapshot is unusable: {error}"
        ))),
    }
}
