//! Human input the owner submits for a waiting task.

use crate::controller_protocol::error::{ProtocolError, ProtocolResult};
use crate::controller_protocol::service::ProtocolService;
use crate::controller_protocol::wire::*;
use crate::domain::AnsweredBy;
use crate::engine::HumanInputDelivery;
use crate::orchestration::{
    CommandActor, CommandRequest, InputRequest, OwnerRef, RunnerState, TaskRecord,
};

impl ProtocolService {
    /// Queues an owner answer for the runner's pending input request.
    pub fn submit_input(
        &self,
        owner: &OwnerRef,
        task_id: &str,
        request: SubmitInputRequest,
    ) -> ProtocolResult<SubmitInputResponse> {
        let record = self.owned_task(owner, task_id)?;
        if request.idempotency_key.trim().is_empty() {
            return Err(ProtocolError::bad_request(
                "missing_idempotency_key",
                "an input needs an idempotency key",
            ));
        }
        crate::controller_protocol::service::tasks::refuse_reserved_key(&request.idempotency_key)?;
        let is_retry = record
            .inputs
            .iter()
            .any(|queued| queued.idempotency_key == request.idempotency_key);
        if !is_retry {
            self.require_input_available(&record, &request)?;
        }
        let outcome = self.control.queue_input(
            &record.task_id,
            InputRequest {
                pending_input_id: request.pending_input_id,
                idempotency_key: request.idempotency_key,
                delivery: engine_delivery(request.delivery),
            },
        )?;
        if !outcome.replayed {
            self.notify(&record.task_id);
            // An answer at a gate with exit scripts holds its exit: they
            // are due now.
            self.wake_observer_claims();
        }
        if !outcome.input.status.is_settled() {
            self.resume_for_work(&record, &outcome.input.idempotency_key)?;
        }
        Ok(SubmitInputResponse {
            input: InputView::from(&outcome.input),
            replayed: outcome.replayed,
        })
    }

    /// Work the owner sent (an answer, an operator command) was stored for a
    /// task that may be paused: resumes it, as the owner's resume would, so
    /// the work reaches the runner of the next start (R13, R14).
    ///
    /// With no free slot the task goes back to the queue instead, at its
    /// own place, and starts when its turn comes: the work never starts an
    /// agent without a slot, and never moves the task past the tasks the
    /// owner put in front of it. A retry of the work resumes the task once. A task that is not paused
    /// (running, or already resumed or queued) needs nothing. Called for a
    /// retry too: a first call that stored the work and failed before the
    /// resume is repaired by it.
    pub(crate) fn resume_for_work(
        &self,
        record: &TaskRecord,
        work_key: &str,
    ) -> ProtocolResult<()> {
        self.resume_from(record, work_key, &[RunnerState::Stopped])
    }

    /// [`Self::resume_for_work`] for the owner's comment, which also goes on
    /// with a task whose workload was lost or whose runner is unknown: the
    /// next launch recovers the step with it.
    pub(crate) fn resume_for_comment(
        &self,
        record: &TaskRecord,
        comment_key: &str,
    ) -> ProtocolResult<()> {
        self.resume_from(
            record,
            comment_key,
            &[
                RunnerState::Stopped,
                RunnerState::Interrupted,
                RunnerState::Unknown,
            ],
        )
    }

    /// Resumes the task for the work of `work_key` when its runner is in one
    /// of `states`: only while that work still waits (the owner's stop
    /// cancels the work and must not be undone by it). A stale generation
    /// does not always mean the task left the state: a slot release or an
    /// environment refresh raises it and keeps the task Stopped. So the task
    /// is read again and the checks run again, for at most 3 tries in total.
    fn resume_from(
        &self,
        record: &TaskRecord,
        work_key: &str,
        states: &[RunnerState],
    ) -> ProtocolResult<()> {
        const MAX_TRIES: u32 = 3;
        let resume_key = crate::orchestration::work_resume_key(work_key);
        for attempt in 1..=MAX_TRIES {
            let current = self.control.task(&record.task_id)?;
            if !states.contains(&current.runner_state) {
                return Ok(());
            }
            if work_is_settled(&current, work_key) || current.receipt(&resume_key).is_some() {
                return Ok(());
            }
            let outcome = self.control.command_with_capacity_from(
                &current.task_id,
                CommandRequest {
                    command: crate::orchestration::OwnerCommand::Resume,
                    idempotency_key: resume_key.clone(),
                    expected_generation: Some(current.generation),
                    actor: CommandActor::Owner,
                    force: false,
                },
                || self.scheduling_policy(),
            );
            match outcome {
                Ok(outcome) => {
                    if !outcome.replayed {
                        self.notify(&current.task_id);
                        self.reschedule();
                        // The scripts a stop held back may run again.
                        self.wake_observer_claims();
                    }
                    return Ok(());
                }
                // The generation moved: read the task again and decide.
                Err(crate::orchestration::OrchestrationError::StaleGeneration { .. }) => {
                    tracing::debug!(
                        task_id = %current.task_id,
                        generation = current.generation,
                        attempt,
                        "resume for stored work met a stale generation"
                    );
                }
                // Someone else moved the task (archived it): the work is
                // stored and goes the way the task goes.
                Err(crate::orchestration::OrchestrationError::IllegalCommand { .. }) => {
                    return Ok(());
                }
                Err(error) => return Err(error.into()),
            }
        }
        Ok(())
    }
}

/// Whether the answer or the operator command keyed `work_key` no longer
/// waits for the runner. A comment is neither, so it never reads as settled.
fn work_is_settled(record: &TaskRecord, work_key: &str) -> bool {
    let input = record
        .inputs
        .iter()
        .find(|input| input.idempotency_key == work_key)
        .map(|input| input.status.is_settled());
    let command = record
        .operator_commands
        .iter()
        .find(|command| command.idempotency_key == work_key)
        .map(|command| command.status.is_settled());
    input.or(command).unwrap_or(false)
}

fn engine_delivery(delivery: narsor_protocol::api::HumanInputDeliveryDto) -> HumanInputDelivery {
    let permission_decision =
        delivery
            .permission_decision
            .map(|decision| crate::engine::actions::PermissionDecision {
                denial_index: decision.denial_index,
                decision: match decision.decision {
                    narsor_protocol::api::PermissionDecisionKindDto::Deny => {
                        crate::engine::actions::PermissionDecisionKind::Deny
                    }
                    narsor_protocol::api::PermissionDecisionKindDto::Allow => {
                        crate::engine::actions::PermissionDecisionKind::Allow
                    }
                },
                scope: decision.scope.map(|scope| match scope {
                    narsor_protocol::api::PermissionGrantScopeDto::ExactOperation => {
                        crate::engine::actions::PermissionGrantScope::ExactOperation
                    }
                    narsor_protocol::api::PermissionGrantScopeDto::CommandGroup => {
                        crate::engine::actions::PermissionGrantScope::CommandGroup
                    }
                    narsor_protocol::api::PermissionGrantScopeDto::Pattern => {
                        crate::engine::actions::PermissionGrantScope::Pattern
                    }
                }),
                pattern: decision.pattern,
                message: decision.message,
            });
    HumanInputDelivery {
        values: delivery.values,
        chosen_label: delivery.chosen_label,
        artifacts: delivery.artifacts,
        variables: delivery.variables,
        comment: delivery.comment,
        agent_message: delivery.agent_message,
        action: delivery.action,
        episode: delivery.episode,
        permission_decision,
        answered_by: AnsweredBy::Operator,
        observer: None,
    }
}

pub(crate) fn protocol_delivery(
    delivery: &HumanInputDelivery,
) -> narsor_protocol::api::HumanInputDeliveryDto {
    narsor_protocol::api::HumanInputDeliveryDto {
        values: delivery.values.clone(),
        chosen_label: delivery.chosen_label.clone(),
        artifacts: delivery.artifacts.clone(),
        variables: delivery.variables.clone(),
        comment: delivery.comment.clone(),
        agent_message: delivery.agent_message.clone(),
        action: delivery.action,
        episode: delivery.episode.clone(),
        permission_decision: delivery.permission_decision.as_ref().map(|decision| {
            narsor_protocol::api::PermissionDecisionDto {
                denial_index: decision.denial_index,
                decision: match decision.decision {
                    crate::engine::actions::PermissionDecisionKind::Deny => {
                        narsor_protocol::api::PermissionDecisionKindDto::Deny
                    }
                    crate::engine::actions::PermissionDecisionKind::Allow => {
                        narsor_protocol::api::PermissionDecisionKindDto::Allow
                    }
                },
                scope: decision.scope.map(|scope| match scope {
                    crate::engine::actions::PermissionGrantScope::ExactOperation => {
                        narsor_protocol::api::PermissionGrantScopeDto::ExactOperation
                    }
                    crate::engine::actions::PermissionGrantScope::CommandGroup => {
                        narsor_protocol::api::PermissionGrantScopeDto::CommandGroup
                    }
                    crate::engine::actions::PermissionGrantScope::Pattern => {
                        narsor_protocol::api::PermissionGrantScopeDto::Pattern
                    }
                }),
                pattern: decision.pattern.clone(),
                message: decision.message.clone(),
            }
        }),
    }
}
