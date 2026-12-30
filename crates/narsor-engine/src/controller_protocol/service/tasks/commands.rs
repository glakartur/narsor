//! Owner commands on a task and moving it in the queue.

use crate::controller_protocol::error::{ProtocolError, ProtocolResult};
use crate::controller_protocol::service::ProtocolService;
use crate::controller_protocol::wire::*;
use crate::domain::TaskId;
use crate::orchestration::{
    CommandActor, CommandOutcome, CommandRequest, MoveTarget, OwnerRef, RunnerState,
};

/// Refuses an owner's idempotency key that starts with a prefix only a
/// policy or an observer may use ([`crate::orchestration::RESERVED_KEY_PREFIXES`]).
pub(crate) fn refuse_reserved_key(key: &str) -> ProtocolResult<()> {
    match crate::orchestration::RESERVED_KEY_PREFIXES
        .iter()
        .find(|(prefix, _)| key.starts_with(prefix))
    {
        Some((prefix, purpose)) => Err(ProtocolError::bad_request(
            "reserved_idempotency_key",
            format!("idempotency keys starting with `{prefix}` are reserved for {purpose}"),
        )),
        None => Ok(()),
    }
}

/// The generation a repeated Start again (`command`, a Start or an older
/// client's Resume) with `idempotency_key` is to expect, so that it gets its
/// receipt. The first send of a Start again of a failed provisioning stored
/// the generation the environment refresh moved to, one more than the owner
/// sent ([`ProtocolService::refresh_failed_provisioning`]). The same send
/// again carries the owner's generation: it is matched to that receipt. Any
/// other generation is left to the control plane, which refuses a key used
/// for another request (`idempotency_key_reused`).
fn refreshed_start_generation(
    record: &crate::orchestration::TaskRecord,
    command: crate::orchestration::OwnerCommand,
    idempotency_key: &str,
    expected_generation: Option<u64>,
) -> Option<u64> {
    let refreshed = expected_generation.and_then(|generation| generation.checked_add(1));
    let matches_refreshed_start = record.receipt(idempotency_key).is_some_and(|receipt| {
        receipt.command == command
            && refreshed.is_some()
            && receipt.expected_generation == refreshed
    });
    if matches_refreshed_start {
        refreshed
    } else {
        expected_generation
    }
}

impl ProtocolService {
    /// Applies an owner command.
    pub fn command(
        &self,
        owner: &OwnerRef,
        task_id: &str,
        request: OwnerCommandRequest,
    ) -> ProtocolResult<OwnerCommandResponse> {
        let record = self.owned_task(owner, task_id)?;
        if request.force && request.command != crate::orchestration::OwnerCommand::Archive {
            return Err(ProtocolError::bad_request(
                "force_not_applicable",
                "only an archive can be forced",
            ));
        }
        if request.idempotency_key.trim().is_empty() {
            return Err(ProtocolError::bad_request(
                "missing_idempotency_key",
                "an owner command needs an idempotency key",
            ));
        }
        refuse_reserved_key(&request.idempotency_key)?;
        let command = request.command;
        // A repeated key is answered with the receipt it got, not judged anew.
        let is_retry = record
            .commands
            .iter()
            .any(|receipt| receipt.idempotency_key == request.idempotency_key);
        if !is_retry {
            if matches!(
                command,
                crate::orchestration::OwnerCommand::Resume
                    | crate::orchestration::OwnerCommand::Start
            ) {
                crate::controller_protocol::service::operator::refuse_unrunnable(&record)?;
            }
            // A forced archive (`narsor-cli task archive --force`) skips the
            // offer: the control plane takes an archive in any state (D115).
            if !request.force {
                self.require_owner_command_available(
                    &record,
                    command,
                    request.expected_generation,
                )?;
            }
        }
        let mut expected_generation = request.expected_generation;
        if is_retry {
            // The task may have moved on since the first send, so the repeat
            // is matched by its stored receipt, not by the state now.
            if matches!(
                command,
                crate::orchestration::OwnerCommand::Start
                    | crate::orchestration::OwnerCommand::Resume
            ) {
                expected_generation = refreshed_start_generation(
                    &record,
                    command,
                    &request.idempotency_key,
                    expected_generation,
                );
            }
        } else if super::actions::owner_action(command, &record) == TaskActionId::Restart {
            // Decided by the action, not the command id: an older client's
            // Resume of an interrupted task is the same Start again, and
            // refreshes the environment as the offer says (#308).
            expected_generation =
                self.refresh_failed_provisioning(owner, &record, expected_generation)?;
        }
        let outcome = self.apply_command_on(
            &record.task_id,
            CommandRequest {
                command,
                idempotency_key: request.idempotency_key,
                expected_generation,
                actor: CommandActor::Owner,
                force: request.force,
            },
        )?;
        let task = outcome.task;
        let queued_for_slot = outcome.receipt.command == crate::orchestration::OwnerCommand::Resume
            && outcome.receipt.runner_state_after == RunnerState::Queued;
        Ok(OwnerCommandResponse {
            task: self.summarize(&task)?,
            receipt: outcome.receipt,
            replayed: outcome.replayed,
            queued_for_slot,
        })
    }

    /// Start again of a failed provisioning also assembles the environment
    /// again (#308): a refresh is requested first, so the start runs with
    /// what the catalog has now. Gives the generation the start is to expect:
    /// the refresh moves it on. Any other task is left as it is.
    fn refresh_failed_provisioning(
        &self,
        owner: &OwnerRef,
        record: &crate::orchestration::TaskRecord,
        expected_generation: Option<u64>,
    ) -> ProtocolResult<Option<u64>> {
        let refreshes = super::view::start_again_refreshes(
            record.runner_state,
            !super::view::has_execution(record),
        );
        if !refreshes || record.environment_refresh_refusal().is_some() {
            return Ok(expected_generation);
        }
        let refreshed = self.control.request_environment_refresh(
            &record.task_id,
            owner.clone(),
            expected_generation,
        )?;
        Ok(expected_generation.map(|_| refreshed.generation))
    }

    /// Applies a command through the control plane with every effect that
    /// follows it, without the owner's offer check. Its only production
    /// caller is [`Self::command`], which checks the offer first unless the
    /// archive is forced (through [`Self::apply_command_on`]); tests call it to reach what the control
    /// plane still takes but the owner's offer no longer allows, such as an
    /// archive at a gate, which runs the gate's exit scripts once (D78, D80).
    pub fn apply_command(
        &self,
        task_id: &TaskId,
        request: CommandRequest,
    ) -> ProtocolResult<CommandOutcome> {
        self.apply_command_on(task_id, request)
    }

    /// [`Self::apply_command`], whose capacity the command may take.
    fn apply_command_on(
        &self,
        task_id: &TaskId,
        request: CommandRequest,
    ) -> ProtocolResult<CommandOutcome> {
        let command = request.command;
        let outcome = self
            .control
            .command_with_capacity_from(task_id, request, || self.scheduling_policy())?;
        if command == crate::orchestration::OwnerCommand::Archive {
            // Archive removes the task's materials too (U9) — also on a
            // replay, which finishes a purge a crash may have cut short.
            self.purge_materials(task_id);
            // Its gate can never be answered now (R19). The archived record
            // says whether its exit scripts still run once (R18): their
            // entry then stays until they did.
            self.drop_queue_entry_of(&outcome.task);
            // A task archived at a gate with exit scripts runs them once
            // (not after a forced archive, D115).
            self.wake_observer_claims();
        }
        if outcome.replayed {
            return Ok(outcome);
        }
        self.notify(task_id);
        // An archive can release a slot for queued work.
        self.reschedule();
        if matches!(
            command,
            crate::orchestration::OwnerCommand::Start | crate::orchestration::OwnerCommand::Resume
        ) {
            // The scripts a stop held back may run again.
            self.wake_observer_claims();
        }
        Ok(CommandOutcome {
            task: self.control.task(task_id)?,
            ..outcome
        })
    }

    /// Moves a queued task within the queue and re-evaluates
    /// the queue (R1). Never stops or reorders anything holding compute.
    pub fn move_task(
        &self,
        owner: &OwnerRef,
        task_id: &str,
        request: MoveTaskRequest,
    ) -> ProtocolResult<TaskSummary> {
        let record = self.owned_task(owner, task_id)?;
        let target = match request.target {
            MoveTaskTarget::Before(anchor) => {
                let anchor = TaskId::parse(anchor).map_err(|error| {
                    ProtocolError::bad_request("invalid_task_id", error.to_string())
                })?;
                // An anchor of another owner is refused like one that does
                // not exist: its existence is not the caller's to learn.
                if self.owned_task(owner, anchor.as_str()).is_err() {
                    return Err(
                        crate::orchestration::OrchestrationError::InvalidMoveAnchor {
                            task_id: record.task_id.clone(),
                            anchor,
                            reason: "the anchor is not one of your tasks",
                        }
                        .into(),
                    );
                }
                MoveTarget::Before(anchor)
            }
            MoveTaskTarget::After(anchor) => {
                let anchor = TaskId::parse(anchor).map_err(|error| {
                    ProtocolError::bad_request("invalid_task_id", error.to_string())
                })?;
                // Keep the same owner-scoped indistinguishability as Before.
                if self.owned_task(owner, anchor.as_str()).is_err() {
                    return Err(
                        crate::orchestration::OrchestrationError::InvalidMoveAnchor {
                            task_id: record.task_id.clone(),
                            anchor,
                            reason: "the anchor is not one of your tasks",
                        }
                        .into(),
                    );
                }
                MoveTarget::After(anchor)
            }
            MoveTaskTarget::Top => MoveTarget::Top,
            MoveTaskTarget::Bottom => MoveTarget::Bottom,
        };
        self.require_movable(&record, request.expected_generation)?;
        let (_, changed) =
            self.control
                .move_task(&record.task_id, &target, request.expected_generation)?;
        if changed {
            self.notify(&record.task_id);
            self.reschedule();
        }
        self.owned_summary(owner, &record.task_id)
    }
}
