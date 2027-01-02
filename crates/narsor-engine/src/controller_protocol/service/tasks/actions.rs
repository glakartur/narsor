//! What the owner can do to a task now, and why not (R1, R2, R4).
//!
//! One pure function of the task's summary, [`unavailable_reason`], says for
//! every action whether it can be done and, when it cannot, why in words for
//! the owner. [`offer`] fills [`TaskSummary::actions`] with the actions it
//! allows, each described whole (name, effect, risk, submenu, fields and the
//! command to send), so a client draws them without knowing what they mean.
//! The paths that send a command ask it again at the moment of sending
//! ([`ProtocolService::require_available`]), so what a client was shown and
//! what the server accepts cannot disagree.
//!
//! The reasons are the ones the TUI gave before the server took over the
//! decision; their words are kept.

use narsor_protocol::api::{
    ExecutionStatusDto, HumanInputActionDto, HumanInputDeliveryDto, InputContinuationView,
    PendingHumanInputView, PermissionDecisionDto, PermissionDecisionKindDto,
};
use narsor_protocol::controller::{
    placeholder, AttentionKind, Freshness, GateExitView, OperatorCommand, PauseReason, RunnerState,
    StepKind, SubmitCommentRequest, SubmitCommentResponse, SubmitInputRequest, TaskActionField,
    TaskActionFieldKind, TaskActionId, TaskActionKind, TaskActionOffer, TaskActionOption,
    TaskActionSend, TaskActionSurface, TaskState, TaskSummary, TransitionOffer,
};
use narsor_protocol::display::{loss_state, LossState};
use serde::Deserialize as _;

use super::view::{at_workflow_terminal_state, never_started, start_again_refreshes};
use crate::controller_protocol::error::{ProtocolError, ProtocolResult};
use crate::controller_protocol::service::ProtocolService;
use crate::orchestration::{
    environment_refresh_refusal, lifecycle, OwnerCommand, TaskRecord, STOPPING_REFUSAL,
};

/// Every action of the offer, in the order a client lists them.
const OFFERED: [TaskActionId; 16] = [
    TaskActionId::Comment,
    TaskActionId::Answer,
    TaskActionId::Approve,
    TaskActionId::Reject,
    TaskActionId::AllowPermission,
    TaskActionId::DenyPermission,
    TaskActionId::Pause,
    TaskActionId::Stop,
    TaskActionId::Resume,
    TaskActionId::ReleaseSlot,
    TaskActionId::Transition,
    TaskActionId::SelectStep,
    TaskActionId::Restart,
    TaskActionId::RefreshEnvironment,
    TaskActionId::Clone,
    TaskActionId::Archive,
];

/// The offer of `task`: the actions that can be done now, each described
/// whole (R1–R4 of the panel of actions). An action that cannot be done is
/// not in it; its reason is the server's answer when it is sent anyway.
pub(super) fn offer(task: &TaskSummary) -> Vec<TaskActionOffer> {
    OFFERED
        .into_iter()
        .enumerate()
        .filter(|(_, id)| match id {
            TaskActionId::Transition => exit_choice_reason(task).is_none(),
            // A stopped task is continued by an exit, a step or a comment;
            // a plain resume has something to do only where an exit waits.
            TaskActionId::Resume => exit_waiting_for_resume(task).is_some(),
            _ => unavailable_reason(task, *id).is_none(),
        })
        .map(|(position, id)| {
            let mut offer = describe(task, id);
            offer.order = u32::try_from(position).unwrap_or(u32::MAX) * 10;
            offer.options = options(task, id);
            offer
        })
        .collect()
}

// ---------------------------------------------------------------------
// What an action is, in words
// ---------------------------------------------------------------------

/// The name of the field of a comment for the agent.
const COMMENT_FIELD: &str = narsor_protocol::panel::COMMENT_FIELD;

/// `id` described for `task`, as a client draws it. Only for an available
/// action: the words say what it does now.
fn describe(task: &TaskSummary, id: TaskActionId) -> TaskActionOffer {
    let leaf = |label: &str, description: String, send: TaskActionSend| {
        let mut offer = TaskActionOffer::described(id, label, description);
        offer.send = Some(send);
        offer
    };
    let conversation = |label: &str, description: &str| {
        let mut offer = TaskActionOffer::described(id, label, description);
        offer.surface = TaskActionSurface::Conversation;
        offer
    };
    match id {
        TaskActionId::Resume => leaf(
            "Continue",
            format!(
                "Resumes the task. Its gate is left by {}, which was ordered before the pause. \
                 To leave the gate another way, choose another exit instead.",
                exit_waiting_for_resume(task)
                    .map_or_else(|| "the ordered exit".to_string(), exit_name)
            ),
            TaskActionSend::owner(OwnerCommand::Resume),
        ),
        TaskActionId::Pause => leaf(
            "Pause",
            "Waits until the running work finishes its step. Then the task stops at a safe point \
             and gives back its compute resources. The storage stays. For a task that waits for \
             a usage limit, it cancels the planned resume."
                .to_string(),
            TaskActionSend::owner(OwnerCommand::Pause),
        ),
        TaskActionId::Stop => {
            let mut offer = leaf(
                "Stop",
                stop_description(task),
                TaskActionSend::operator(&OperatorCommand::StopStep),
            );
            offer.irreversible = true;
            offer
        }
        TaskActionId::ReleaseSlot if failed_step_waiting(task) => leaf(
            "Release slot",
            format!(
                "The step failed, and the task waits for you. This action stops the task now, \
                 not after the waiting time, and frees its slot. After the stop you can use {}.",
                after_failed_step_stop(task)
            ),
            TaskActionSend::owner(OwnerCommand::ReleaseSlot),
        ),
        TaskActionId::ReleaseSlot => leaf(
            "Release slot",
            "The task waits for you. This action stops it now, not after the waiting time. The \
             slot becomes free. You can resume the task later."
                .to_string(),
            TaskActionSend::owner(OwnerCommand::ReleaseSlot),
        ),
        TaskActionId::Transition => transition_menu(task),
        TaskActionId::SelectStep => step_menu(task),
        TaskActionId::Restart if failed_step_waiting(task) => restart_failed_step(task),
        TaskActionId::Restart if stopped_at_gate(task) => leaf(
            "Start again",
            "Resumes the stopped task and starts its gate step again from the beginning. The gate \
             asks again. When the queue watches the gate, the exit scripts run first, then the \
             entry scripts."
                .to_string(),
            TaskActionSend::operator(&OperatorCommand::RestartStep {
                note: None,
                failure_key: None,
            }),
        ),
        // A stopped task starts its script step again through the runner; an
        // interrupted one starts anew through the owner's command.
        TaskActionId::Restart if task.runner_state == RunnerState::Stopped => leaf(
            "Start again",
            "Starts the script step of the stopped task again from the beginning.".to_string(),
            TaskActionSend::operator(&OperatorCommand::RestartStep {
                note: None,
                failure_key: None,
            }),
        ),
        // A gate that waits for its answer asks again, in a new episode
        // (R16): the runner starts the step anew.
        TaskActionId::Restart if waits_at_gate(task) => leaf(
            "Start again",
            "Closes the current wait and starts the gate step again from the beginning. The gate \
             asks again. When the queue watches the gate, the exit scripts run first, then the \
             entry scripts."
                .to_string(),
            TaskActionSend::operator(&OperatorCommand::RestartStep {
                note: None,
                failure_key: None,
            }),
        ),
        // A failed provisioning: the start also asks for its environment
        // again, so one retry takes what changed in the catalog (#308).
        TaskActionId::Restart if refreshes_on_start(task) => leaf(
            "Start again",
            "Assembles the environment of the task again from the current catalog and tries \
             the preparation once more on the same storage."
                .to_string(),
            TaskActionSend::owner(OwnerCommand::Start),
        ),
        TaskActionId::Restart => leaf(
            "Start again",
            "Starts the interrupted task again on the same storage.".to_string(),
            TaskActionSend::owner(OwnerCommand::Start),
        ),
        TaskActionId::RefreshEnvironment if failed_step_waiting(task) => leaf(
            "Refresh environment",
            format!(
                "First stops the task at a safe point; it keeps its slot until the wait for you \
                 would end. Then reads the environment of the task from the current catalog: \
                 images, profile, secrets and tools. The task gets it at its next start. The \
                 storage stays. After the stop you can use {}.",
                after_failed_step_stop(task)
            ),
            TaskActionSend::RefreshEnvironment,
        ),
        TaskActionId::RefreshEnvironment => leaf(
            "Refresh environment",
            "Reads the environment of the task from the current catalog: images, profile, \
             secrets and tools. The task gets it at its next start. The storage stays. When \
             nothing changed, the task stays as it is."
                .to_string(),
            TaskActionSend::RefreshEnvironment,
        ),
        TaskActionId::Clone => leaf(
            "Clone",
            "Opens the new-task form filled from this task: ticket, title, workflow, inputs and \
             repositories, read against the current catalogue. The new task is separate from \
             this one."
                .to_string(),
            TaskActionSend::Clone,
        ),
        TaskActionId::Archive => {
            let mut offer = leaf(
                "Archive",
                "Deletes the workload and the storage of the task. The task moves to History. You \
                 cannot undo this."
                    .to_string(),
                TaskActionSend::owner(OwnerCommand::Archive),
            );
            offer.irreversible = true;
            offer
        }
        TaskActionId::Comment => {
            let effect = comment_effect(task);
            let mut offer = conversation("Write to the agent", effect);
            offer.effect = Some(effect.to_string());
            offer.fields =
                vec![
                    TaskActionField::new(COMMENT_FIELD, TaskActionFieldKind::Multiline).required(),
                ];
            offer.send = Some(TaskActionSend::Comment {
                field: COMMENT_FIELD.to_string(),
            });
            offer
        }
        TaskActionId::Answer => conversation("Answer", "Answers the request of the task."),
        TaskActionId::Approve => conversation("Approve", "Approves the result of the agent."),
        TaskActionId::Reject => conversation("Reject", "Rejects the result of the agent."),
        TaskActionId::AllowPermission => {
            conversation("Allow", "Gives the agent the permission it asks for.")
        }
        TaskActionId::DenyPermission => {
            conversation("Deny", "Refuses the agent the permission it asks for.")
        }
        TaskActionId::Interrupt | TaskActionId::Unrecognized => {
            conversation("Action", "An action that is not in the offer.")
        }
    }
}

/// What a stop of `task` does, naming the step it cuts.
fn stop_description(task: &TaskSummary) -> String {
    if failed_step_waiting(task) {
        return format!(
            "No step runs: the step failed. The task stops at a safe point and gives back its \
             compute resources. It keeps its slot until the wait for you would end. After the \
             stop you can use {}.",
            after_failed_step_stop(task)
        );
    }
    let step = task
        .runner
        .as_ref()
        .and_then(|runner| runner.execution_cursor.current_state.as_deref())
        .map(one_line)
        .filter(|step| !step.trim().is_empty());
    let first = match step {
        Some(step) => format!("Cuts the work in step \"{step}\" at once."),
        None => "Cuts the running work at once.".to_string(),
    };
    let exit = task
        .ordered_exit
        .as_ref()
        .map(|exit| {
            format!(
                " Cancels {}, unless the runner already took it: the gate stays open, and you \
                 choose again.",
                exit_name(exit)
            )
        })
        .unwrap_or_default();
    format!(
        "{first}{exit} The task stops at a safe point and gives back its compute resources. The agent \
         session stays. A script starts from the beginning of the step. The command goes to the \
         runner, and the result shows in the status bar."
    )
}

/// The actions the owner has once a failed step is stopped, by their labels
/// in the offer: what the offer gives a `Stopped` task whose execution
/// failed ([`stopped_in_script_step`], [`stopped_by_loss_or_failure`]).
fn after_failed_step_stop(task: &TaskSummary) -> &'static str {
    if stopped_in_script_step(task) {
        "Start again, Change step, Refresh environment or Write to the agent"
    } else {
        "Change step, Refresh environment or Write to the agent"
    }
}

/// Start again of a failed step whose runner waits: the runner runs the step
/// again, no new workload. The restart names the failure it answers (KTD9),
/// so a restart sent late is refused by the runner on a newer failure. An
/// agent's step takes a note for the agent's next attempt.
fn restart_failed_step(task: &TaskSummary) -> TaskActionOffer {
    let agent = current_step_kind(task).is_some_and(StepKind::runs_agent);
    let description = if agent {
        "Runs the failed step again from the beginning, in the runner that waits. No new \
         workload starts. The note goes to the next attempt of the agent."
    } else {
        "Runs the failed step again from the beginning, in the runner that waits. No new \
         workload starts."
    };
    let mut offer = TaskActionOffer::described(TaskActionId::Restart, "Start again", description);
    let note = agent.then(|| {
        offer.fields = vec![
            TaskActionField::new(COMMENT_FIELD, TaskActionFieldKind::Multiline)
                .hinted("note for the next attempt of the agent, optional"),
        ];
        placeholder(COMMENT_FIELD)
    });
    let failure_key = task
        .attention
        .iter()
        .find(|item| item.kind == AttentionKind::FailedStep)
        .map(|item| item.waiting_id.clone());
    offer.send = Some(TaskActionSend::operator(&OperatorCommand::RestartStep {
        note,
        failure_key,
    }));
    offer
}

/// The kind of the step the task is in, when the summary lists the steps.
fn current_step_kind(task: &TaskSummary) -> Option<StepKind> {
    let current = task
        .runner
        .as_ref()?
        .execution_cursor
        .current_state
        .as_deref()?;
    task.steps
        .iter()
        .flatten()
        .find(|step| step.id == current)
        .map(|step| step.kind)
}

/// The ordered `exit` of the watched gate, in words.
fn exit_name(exit: &GateExitView) -> String {
    match &exit.choice {
        Some(choice) => format!("the exit \"{}\"", one_line(choice)),
        None => "the restart of its step".to_string(),
    }
}

/// The ordered exit that a resume of the stopped `task` carries out.
fn exit_waiting_for_resume(task: &TaskSummary) -> Option<&GateExitView> {
    task.ordered_exit
        .as_ref()
        .filter(|exit| exit.waits_for_resume)
}

/// The label and the description of one exit, as the submenu and the form of
/// the panel both show it.
pub(super) fn exit_words(exit: &narsor_protocol::controller::TransitionExit) -> (String, String) {
    let said = exit
        .description
        .as_deref()
        .filter(|text| !text.trim().is_empty())
        .unwrap_or("The workflow does not describe this exit.");
    (
        format!("{} → {}", one_line(&exit.label), one_line(&exit.target)),
        format!("{said}\nGoes to state \"{}\".", one_line(&exit.target)),
    )
}

/// The manual transition: a submenu of the exits of the current state. The
/// forced jump is not an exit; it stays a command of the CLI.
fn transition_menu(task: &TaskSummary) -> TaskActionOffer {
    let mut menu = TaskActionOffer::described(
        TaskActionId::Transition,
        "Choose exit",
        "Ends the current step with the chosen exit of the workflow. The list shows the exits of the current state.",
    );
    menu.kind = TaskActionKind::Submenu;
    let Some(offer) = task.manual_transitions.as_ref() else {
        return menu;
    };
    for exit in &offer.exits {
        let (label, description) = exit_words(exit);
        let mut child = TaskActionOffer::described(TaskActionId::Transition, label, description);
        child.send = Some(TaskActionSend::operator(&OperatorCommand::Transition {
            target: exit.target.clone(),
            forced: false,
            reason: None,
        }));
        menu.children.push(child);
    }
    menu
}

/// Why the offer has no exit choice for `task` now; `None` when it has one.
/// This is the one rule of the offer of *Choose exit* and of the *Action*
/// form of the panel. It does not guard the send: [`unavailable_reason`] does.
pub(super) fn exit_choice_reason(task: &TaskSummary) -> Option<String> {
    if super::panel::keeps_own_panel(task) {
        return Some("the task has its own panel".to_string());
    }
    // The answer of this wait is the choice of an output: its form is the
    // exit choice, and the validator gives every output a transition.
    if waiting(task).is_some_and(|form| {
        matches!(
            form.continuation,
            InputContinuationView::CompleteStep | InputContinuationView::ResolveOutput
        )
    }) {
        return None;
    }
    if let Some(from) = task.manual_transitions.as_ref() {
        if from.exits.is_empty() {
            return Some(format!(
                "state \"{}\" has no exits to choose",
                one_line(&from.from_state)
            ));
        }
    }
    unavailable_reason(task, TaskActionId::Transition)
}

/// The choice of a step: a submenu of every step of the workflow, an agent's
/// step with the field of a comment for its agent.
fn step_menu(task: &TaskSummary) -> TaskActionOffer {
    let description = if failed_step_waiting(task) {
        "First stops the task at a safe point, then resumes it from the chosen step of the \
         workflow. For an agent step you can add a comment."
    } else {
        "Forces the task to go to any step of the workflow, also after it ended. For an agent \
         step you can add a comment."
    };
    let mut menu = TaskActionOffer::described(TaskActionId::SelectStep, "Change step", description);
    menu.kind = TaskActionKind::Submenu;
    for step in task.steps.iter().flatten() {
        let mut child = TaskActionOffer::described(
            TaskActionId::SelectStep,
            one_line(&step.label),
            format!(
                "Resumes the task from step \"{}\" ({}).",
                one_line(&step.id),
                step_kind_name(step.kind)
            ),
        );
        let note = step.kind.runs_agent().then(|| {
            child.fields =
                vec![
                    TaskActionField::new(COMMENT_FIELD, TaskActionFieldKind::Multiline)
                        .hinted("comment for the agent, optional; it does not stay for later runs"),
                ];
            placeholder(COMMENT_FIELD)
        });
        child.send = Some(TaskActionSend::operator(&OperatorCommand::SelectStep {
            target: step.id.clone(),
            note,
        }));
        menu.children.push(child);
    }
    menu
}

/// Why `id` cannot be done to `task` now; `None` when it can.
///
/// [`TaskActionId::Unrecognized`] is not an action of this server.
pub(super) fn unavailable_reason(task: &TaskSummary, id: TaskActionId) -> Option<String> {
    if failed_step_waiting(task) {
        if let Some(verdict) = failed_step_verdict(task, id) {
            return verdict;
        }
    }
    match id {
        TaskActionId::Comment => comment_reason(task),
        TaskActionId::Answer
        | TaskActionId::Approve
        | TaskActionId::Reject
        | TaskActionId::AllowPermission
        | TaskActionId::DenyPermission => decision_reason(task, id),
        TaskActionId::Pause => match task.runner_state {
            // The owner cancels a planned usage resume with a pause, as the
            // control plane accepts it.
            RunnerState::Stopped
                if matches!(task.pause_reason, Some(PauseReason::UsageLimit { .. })) =>
            {
                None
            }
            RunnerState::Stopped => {
                Some(not_running(task).unwrap_or_else(|| state_phrase(task).to_string()))
            }
            RunnerState::PauseRequested => Some("the task is already pausing".to_string()),
            _ => not_running(task),
        },
        // Resume is a command of the stopped runner, whatever the owner sees
        // the task as: a finished task without a slot resumes too.
        TaskActionId::Resume => match task.runner_state {
            RunnerState::Stopped => None,
            RunnerState::PauseRequested => Some("the task is already pausing".to_string()),
            _ => Some(state_phrase(task).to_string()),
        },
        // Not in the offer any more (the offer has `Stop`); an older client
        // may still send it, and it keeps its rule.
        TaskActionId::Interrupt => not_running(task).or(runner_unreachable(task)),
        TaskActionId::Stop => match task.runner_state {
            RunnerState::PauseRequested => runner_unreachable(task),
            _ => not_running(task).or(runner_unreachable(task)),
        },
        TaskActionId::ReleaseSlot => {
            if task.slot_release_pending
                || (task.runner_state == RunnerState::Stopped && task.holds_slot)
            {
                None
            } else if !task.holds_slot {
                Some("the task does not hold a slot".to_string())
            } else {
                Some("the task does not wait for the operator".to_string())
            }
        }
        TaskActionId::SelectStep => select_step_reason(task),
        // A stopped task has no runner to reach: its exit waits for the
        // next start.
        TaskActionId::Transition => {
            if task.runner_state != RunnerState::Stopped {
                if let Some(reason) = not_running(task).or(runner_unreachable(task)) {
                    return Some(reason);
                }
            }
            match &task.manual_transitions {
                None => Some("the server did not give the exits of the current state".to_string()),
                Some(offer) if offer.exits.is_empty() && !has_override(task) => Some(format!(
                    "state \"{}\" has no exits and does not allow an override",
                    one_line(&offer.from_state)
                )),
                Some(_) => None,
            }
        }
        TaskActionId::Restart => match task.runner_state {
            RunnerState::Interrupted | RunnerState::Unknown => None,
            RunnerState::Stopped if stopped_in_script_step(task) || stopped_at_gate(task) => None,
            RunnerState::Stopped => Some(format!(
                "{} — the step is not a script or a gate; write a comment or choose a step",
                state_phrase(task)
            )),
            _ if provisioning_failed(task) => None,
            _ if waits_at_gate(task) => runner_unreachable(task),
            _ if runner_alive(task) => Some(
                "the task is running — there is something to stop, nothing to start again"
                    .to_string(),
            ),
            RunnerState::PauseRequested => {
                Some(format!("{} — wait until it stops", state_phrase(task)))
            }
            _ => Some(state_phrase(task).to_string()),
        },
        // Whether the execution reached a terminal state of its workflow is
        // read from the record ([`archive_reason`], D80); the summary alone
        // only says the task is already archiving or archived.
        TaskActionId::Archive if task.runner_state.is_archival() => {
            Some("the task is being archived".to_string())
        }
        TaskActionId::Archive => None,
        // Start again of a failed provisioning already assembles the
        // environment again: one action, not two (#308).
        TaskActionId::RefreshEnvironment if refreshes_on_start(task) => Some(
            "the provisioning failed — Start again assembles the environment again".to_string(),
        ),
        // The command's own rule, so the offer and the send agree.
        TaskActionId::RefreshEnvironment => environment_refresh_refusal(
            task.runner_state,
            task.state,
            task.holds_slot,
            failed_step_waiting(task),
        ),
        // Any task, active or archived, can be the start of a new one. A
        // workflow gone from the catalogue is refused when the draft is read.
        TaskActionId::Clone => None,
        TaskActionId::Unrecognized => Some("the server does not know this action".to_string()),
    }
}

/// Why `task` cannot be moved in the queue now. Moving is an operation on the
/// queue itself: only a task that waits there (not one admitted and about to
/// start) can be moved. The queue move is not part of the offer; the client
/// keeps it local, and this is only the server's own check at the send.
fn move_reason(task: &TaskSummary) -> Option<String> {
    match task.runner_state {
        RunnerState::Queued => None,
        _ => Some("the task is not in the queue".to_string()),
    }
}

/// What the offer says of `id` for a failed step whose runner waits
/// ([`failed_step_waiting`], #324); `None` leaves `id` to the general rule.
/// Nothing runs, so nothing is paused or interrupted: Stop and Start again
/// go to the runner that waits, and Change step and Refresh environment
/// stop the task at a safe point first. A reason here names only actions
/// the offer gives in this state.
fn failed_step_verdict(task: &TaskSummary, id: TaskActionId) -> Option<Option<String>> {
    let unreachable = runner_unreachable(task);
    let reason = match id {
        TaskActionId::Restart | TaskActionId::Stop => return Some(unreachable),
        TaskActionId::Pause | TaskActionId::Interrupt | TaskActionId::Resume => {
            "the step failed and nothing runs — stop the task or start the step again"
        }
        TaskActionId::Transition => "the step failed — start the step again or change the step",
        TaskActionId::Comment => "the step failed — stop the task, then write to the agent",
        _ => return None,
    };
    // A runner that does not answer refuses Stop and Start again too: the
    // reason is then the runner's, never one that sends the owner to them.
    Some(Some(unreachable.unwrap_or_else(|| reason.to_string())))
}

/// Why the owner cannot choose a step of the workflow now.
fn select_step_reason(task: &TaskSummary) -> Option<String> {
    if task.runner_state != RunnerState::Stopped && !failed_step_waiting(task) {
        return Some(format!(
            "{} — you can choose a step when the task is stopped or finished",
            state_phrase(task)
        ));
    }
    match &task.steps {
        Some(steps) if !steps.is_empty() => None,
        _ => Some("the server did not give the steps of the workflow".to_string()),
    }
}

/// Whether the task is stopped in a step that is a script.
fn stopped_in_script_step(task: &TaskSummary) -> bool {
    let Some(cursor) = task.runner.as_ref().map(|runner| &runner.execution_cursor) else {
        return false;
    };
    let by_steps = cursor.current_state.as_deref().and_then(|current| {
        task.steps
            .iter()
            .flatten()
            .find(|step| step.id == current)
            .map(|step| step.kind == StepKind::Script)
    });
    by_steps.unwrap_or(cursor.current_action_type.as_deref() == Some("script"))
}

/// Whether the task is stopped at a gate that waits for its answer, also
/// when an ordered exit took the wait off the attention list.
fn stopped_at_gate(task: &TaskSummary) -> bool {
    task.runner_state == RunnerState::Stopped
        && !matches!(task.state, TaskState::Finished | TaskState::Archived)
        && pending_form(task)
            .is_some_and(|form| form.continuation == InputContinuationView::CompleteStep)
}

/// The kind of a step in words for the owner.
fn step_kind_name(kind: StepKind) -> &'static str {
    match kind {
        StepKind::Agent => "agent",
        StepKind::Profile => "profile",
        StepKind::Script => "script",
        StepKind::Human => "human",
        StepKind::Decision => "decision",
        StepKind::Terminal => "end",
        StepKind::Unrecognized => "unknown",
    }
}

/// What the offer says `id` has to choose from.
pub(super) fn options(task: &TaskSummary, id: TaskActionId) -> Vec<TaskActionOption> {
    match id {
        TaskActionId::Answer => waiting(task)
            .map(|form| {
                form.outputs
                    .into_iter()
                    .map(|output| TaskActionOption {
                        label: output.label,
                        description: output.description,
                    })
                    .collect()
            })
            .unwrap_or_default(),
        TaskActionId::SelectStep => task
            .steps
            .iter()
            .flatten()
            .map(|step| TaskActionOption {
                label: step.id.clone(),
                description: Some(step_kind_name(step.kind).to_string()),
            })
            .collect(),
        TaskActionId::Transition => task
            .manual_transitions
            .iter()
            .flat_map(|offer| &offer.exits)
            .map(|exit| TaskActionOption {
                label: format!("{} → {}", exit.label, exit.target),
                description: exit.description.clone(),
            })
            .collect(),
        _ => Vec::new(),
    }
}

// ---------------------------------------------------------------------
// The wait on the owner
// ---------------------------------------------------------------------

/// The request the task waits on the owner to answer: the runner's pending
/// input, as long as it is still among the things the task waits for (an
/// answer queued for it takes it off the attention list).
pub(super) fn waiting(task: &TaskSummary) -> Option<PendingHumanInputView> {
    let pending = task.runner.as_ref()?.pending_input.as_ref()?;
    let waits = task.attention.iter().any(|item| {
        item.waiting_id == pending.id
            && matches!(
                item.kind,
                AttentionKind::Question
                    | AttentionKind::Approval
                    | AttentionKind::Problem
                    | AttentionKind::EntryLimit
            )
    });
    if !waits {
        return None;
    }
    pending_form(task)
}

/// The form of the runner's pending input, whether or not it still waits.
fn pending_form(task: &TaskSummary) -> Option<PendingHumanInputView> {
    let pending = task.runner.as_ref()?.pending_input.as_ref()?;
    PendingHumanInputView::deserialize(&pending.form).ok()
}

/// Whether the live runner of `task` waits at a gate (a form or a decision
/// that completes its step) that a restart starts again as a new episode.
///
/// An older runner refuses the restart of a gate; there is no capability
/// to ask it first, so its refusal comes back as the command's verdict.
fn waits_at_gate(task: &TaskSummary) -> bool {
    runner_alive(task)
        && waiting(task)
            .is_some_and(|form| form.continuation == InputContinuationView::CompleteStep)
}

/// Why a decision of the pending request (an answer, an approval, a
/// permission) is not one the task waits for.
fn decision_reason(task: &TaskSummary, id: TaskActionId) -> Option<String> {
    let (accepts, wanted): (&[InputContinuationView], &str) = match id {
        TaskActionId::Approve | TaskActionId::Reject => {
            (&[InputContinuationView::ApproveOutput], "an approval")
        }
        TaskActionId::AllowPermission | TaskActionId::DenyPermission => (
            &[InputContinuationView::ResolvePermission],
            "a permission decision",
        ),
        _ => (
            &[
                InputContinuationView::CompleteStep,
                InputContinuationView::ResumeAgent,
                InputContinuationView::ResolveOutput,
                InputContinuationView::EntryLimit,
            ],
            "an answer",
        ),
    };
    match waiting(task) {
        // The control plane holds a person's answer at a watched gate until
        // the stop reaches its safe point; offer it by the same rule.
        Some(form)
            if form.continuation == InputContinuationView::CompleteStep
                && accepts.contains(&form.continuation)
                && task.owner_stop
                && task.runner_state == RunnerState::PauseRequested =>
        {
            Some(STOPPING_REFUSAL.to_string())
        }
        Some(form) if accepts.contains(&form.continuation) => None,
        _ => Some(format!("the task does not wait for {wanted}")),
    }
}

/// Why the owner cannot comment on the task now.
///
/// A comment has somewhere to go at a question of the agent, an approval, a
/// permission, a pause of the operator, and a stop on a lost workload or a
/// failed step ([`stopped_by_loss_or_failure`]). A problem of the runner and
/// a failed provisioning are not among them.
pub(super) fn comment_reason(task: &TaskSummary) -> Option<String> {
    if let Some(form) = waiting(task) {
        return match form.continuation {
            InputContinuationView::ResumeAgent
            | InputContinuationView::ResolveOutput
            | InputContinuationView::ApproveOutput
            | InputContinuationView::ResolvePermission => None,
            // No agent session waits for a message at these two.
            InputContinuationView::CompleteStep
            | InputContinuationView::EntryLimit
            | InputContinuationView::Unrecognized => Some(format!(
                "{} — this request does not take a comment, answer it",
                state_phrase(task)
            )),
        };
    }
    if task.runner_state == RunnerState::Stopped && task.state == TaskState::Paused {
        return None;
    }
    if stopped_by_loss_or_failure(task) {
        return None;
    }
    if task.state == TaskState::Queued {
        return Some(format!(
            "{} — there is no agent session yet",
            state_phrase(task)
        ));
    }
    Some(format!(
        "{} — you can comment at a question, an approval, a permission request and in a pause",
        state_phrase(task)
    ))
}

/// What a comment does to `task`, in words: the server picks the effect by
/// the way the task is stopped (KTD4), and the owner should not have to guess.
fn comment_effect(task: &TaskSummary) -> &'static str {
    match waiting(task).map(|form| form.continuation) {
        Some(InputContinuationView::ResolvePermission) => {
            "Denies the permission with a note: the agent resumes its session with your text. A \
             comment never grants permission."
        }
        Some(InputContinuationView::ApproveOutput) => {
            "Does not approve the result: the agent resumes its session with your note."
        }
        Some(_) => "Sends a message to the agent in the same session.",
        None if stopped_by_loss_or_failure(task) => {
            let resumable = task
                .runner
                .as_ref()
                .is_some_and(|runner| runner.agent_session_resumable);
            if resumable {
                "Resumes the step in the same agent session. The agent gets your text and keeps \
                 the context of the step."
            } else {
                "Note: the agent session cannot be resumed. The step starts again in a new \
                 session, and the agent gets your text as a note."
            }
        }
        None => "Sends the text to the agent and resumes the task in one step.",
    }
}

/// Whether `task` stopped on a lost workload or a failed step, where the
/// owner's comment goes on with the step: paused or in error with its
/// workload lost, in error while nobody knows whether its workload still
/// runs, or stopped on a failed execution. A lost or unknown workload takes
/// the comment only while its execution can go on with a step (running,
/// paused, unknown or failed), not while it waits for an event or has ended.
/// A failed provisioning never had an execution, so no agent takes the
/// comment (#308).
fn stopped_by_loss_or_failure(task: &TaskSummary) -> bool {
    if provisioning_failed(task) {
        return false;
    }
    match (task.state, task.runner_state) {
        (TaskState::Paused | TaskState::Error, RunnerState::Interrupted)
        | (TaskState::Error, RunnerState::Unknown) => task.runner.as_ref().is_none_or(|runner| {
            matches!(
                runner.execution_status,
                ExecutionStatusDto::Running
                    | ExecutionStatusDto::Paused
                    | ExecutionStatusDto::Unknown
                    | ExecutionStatusDto::Failed
            )
        }),
        (TaskState::Error, RunnerState::Stopped) => task
            .runner
            .as_ref()
            .is_some_and(|runner| runner.execution_status == ExecutionStatusDto::Failed),
        _ => false,
    }
}

// ---------------------------------------------------------------------
// What the task is
// ---------------------------------------------------------------------

/// What the task is, as a clause that begins a reason.
fn state_phrase(task: &TaskSummary) -> &'static str {
    if task.runner_state == RunnerState::Interrupted {
        return "the task is interrupted";
    }
    match task.state {
        TaskState::Queued => "the task is in the queue",
        TaskState::Running => "the task is running",
        TaskState::HumanNeeded => "the task waits for an answer",
        TaskState::Paused if task.runner_state == RunnerState::Stopped && task.holds_slot => {
            "the task is paused and holds a slot"
        }
        TaskState::Paused if task.holds_slot => "the task is pausing",
        TaskState::Paused => "the task is paused",
        TaskState::Finished => "the task is finished",
        TaskState::Error if execution_failed(task) => "the step failed",
        TaskState::Error => "the task is interrupted",
        TaskState::Archived => "the task is being archived",
        TaskState::Unrecognized => "the task is in an unknown state",
    }
}

/// Whether the runner of the task is alive and asked about its step: the task
/// runs, or waits for an answer with the slot still held.
pub(super) fn runner_alive(task: &TaskSummary) -> bool {
    if task.runner_state == RunnerState::Interrupted {
        // Its workload is gone, whatever the owner sees while the resume
        // policy still tries.
        return false;
    }
    match task.state {
        TaskState::Running => true,
        TaskState::HumanNeeded => task.holds_slot,
        _ => false,
    }
}

/// Whether the runner last reported a failed execution.
fn execution_failed(task: &TaskSummary) -> bool {
    task.runner
        .as_ref()
        .is_some_and(|runner| runner.execution_status == ExecutionStatusDto::Failed)
}

/// Whether the step of `task` failed and its runner only waits for the
/// owner (#324): the runner runs, its execution failed, and nothing runs.
/// The summary's side of [`TaskRecord::failed_step_waits`], the rule the
/// sends follow.
pub(super) fn failed_step_waiting(task: &TaskSummary) -> bool {
    task.runner_state == RunnerState::Running
        && execution_failed(task)
        && !provisioning_failed(task)
}

/// Whether the control plane could not prepare the workspace.
fn provisioning_failed(task: &TaskSummary) -> bool {
    task.attention
        .iter()
        .any(|item| item.kind == AttentionKind::ProvisioningFailed)
}

/// Whether Start again of `task` also assembles its environment again
/// ([`start_again_refreshes`], the rule the command follows too).
fn refreshes_on_start(task: &TaskSummary) -> bool {
    start_again_refreshes(task.runner_state, provisioning_failed(task))
}

/// Why the task cannot be archived for what its record says (D80): only an
/// execution that sits in a terminal state of its workflow is archived. A
/// stuck task gets there by a manual transition first. A task that never
/// started ([`never_started`]: queued, or its provisioning failed) has no
/// workflow to cut and is archived at once (#118, #308). Read from the record, since the summary does
/// not carry the `terminal` flag of the state.
///
/// An archiving or archived task is not this function's case: its callers
/// settle it first ([`unavailable_reason`] refuses it, and a repeated
/// archive converges in the control plane).
pub(super) fn archive_reason(record: &TaskRecord) -> Option<String> {
    if never_started(record) || at_workflow_terminal_state(record) {
        return None;
    }
    Some(
        "the task is not in a final state of the workflow — you can archive only a finished \
         run; for a task that is stuck, first move it to a final state by hand"
            .to_string(),
    )
}

/// Why Archive is refused at the send: the summary's offer is the one
/// source, since it already weighs the record (D80). The words are the
/// reason the offer left it out for.
fn archive_refusal(summary: &TaskSummary, record: &TaskRecord) -> Option<String> {
    let offered = summary
        .actions
        .iter()
        .flatten()
        .any(|offer| offer.id == TaskActionId::Archive);
    if offered {
        return None;
    }
    unavailable_reason(summary, TaskActionId::Archive).or_else(|| archive_reason(record))
}

/// Why a task is not one whose step can be acted on — `None` when its
/// runner is alive and in a step.
fn not_running(task: &TaskSummary) -> Option<String> {
    let phrase = state_phrase(task);
    if let Some(LossState::AutoResume { attempt, limit }) =
        loss_state(task.runner_state, &task.resume)
    {
        return Some(format!(
            "{phrase} — it resumes by itself (attempt {attempt}/{limit}), or start it again"
        ));
    }
    if runner_alive(task) {
        return None;
    }
    if task.state == TaskState::HumanNeeded {
        return Some(format!("{phrase} — answer, and the task resumes"));
    }
    if task.runner_state == RunnerState::Stopped {
        return Some(format!("{phrase} — write a comment or choose a step"));
    }
    if task.state == TaskState::Error || task.runner_state == RunnerState::Interrupted {
        return Some(format!("{phrase} — start it again"));
    }
    Some(phrase.to_string())
}

/// Why the runner of a running task cannot be asked for anything.
fn runner_unreachable(task: &TaskSummary) -> Option<String> {
    match task.runner.as_ref() {
        None => Some("the runner has not reported yet".to_string()),
        Some(runner) if runner.freshness != Freshness::Live => {
            Some("the runner has not answered for a long time".to_string())
        }
        Some(_) => None,
    }
}

/// Whether the current state of `task` allows an override with somewhere to go.
pub(super) fn has_override(task: &TaskSummary) -> bool {
    task.manual_transitions
        .as_ref()
        .is_some_and(TransitionOffer::has_override)
}

/// `text` on one line, without control characters.
fn one_line(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

// ---------------------------------------------------------------------
// At the send
// ---------------------------------------------------------------------

/// The action an owner command is, as the offer names it. A resume of a task
/// whose workload is gone is the offer's "start again".
pub(super) fn owner_action(command: OwnerCommand, task: &TaskRecord) -> TaskActionId {
    match command {
        OwnerCommand::Pause => TaskActionId::Pause,
        OwnerCommand::ReleaseSlot => TaskActionId::ReleaseSlot,
        OwnerCommand::Archive => TaskActionId::Archive,
        OwnerCommand::Start => TaskActionId::Restart,
        OwnerCommand::Resume
            if matches!(
                task.runner_state,
                RunnerState::Interrupted | RunnerState::Unknown
            ) =>
        {
            TaskActionId::Restart
        }
        OwnerCommand::Resume => TaskActionId::Resume,
    }
}

impl ProtocolService {
    /// Refuses `id` with the reason of the offer when it cannot be done to the
    /// task now.
    ///
    /// Silent where the task has moved on from `expected_generation`: the
    /// control plane refuses that with `stale_generation`, the code clients
    /// know.
    pub(crate) fn require_available(
        &self,
        record: &TaskRecord,
        id: TaskActionId,
        expected_generation: Option<u64>,
    ) -> ProtocolResult<()> {
        if expected_generation.is_some_and(|expected| expected != record.generation) {
            return Ok(());
        }
        let summary = self.summarize(record)?;
        let reason = match id {
            TaskActionId::Archive => archive_refusal(&summary, record),
            _ => unavailable_reason(&summary, id),
        };
        match reason {
            Some(reason) => Err(ProtocolError::conflict("action_unavailable", reason)),
            None => Ok(()),
        }
    }

    /// An owner command of the offer, checked before the control plane sees
    /// it. A command the lifecycle itself refuses (`illegal_command`) or an
    /// archive of an archival task (which converges) is left to it.
    pub(super) fn require_owner_command_available(
        &self,
        record: &TaskRecord,
        command: OwnerCommand,
        expected_generation: Option<u64>,
    ) -> ProtocolResult<()> {
        let checked = match command {
            // An archive of an archiving or archived task converges in the
            // control plane, so it is not refused here.
            OwnerCommand::Archive => !record.runner_state.is_archival(),
            // A command the lifecycle refuses is left to it.
            _ => matches!(
                lifecycle::command_effect(record.runner_state, command),
                lifecycle::CommandEffect::Transition(_)
            ),
        };
        if !checked {
            return Ok(());
        }
        self.require_available(record, owner_action(command, record), expected_generation)
    }

    /// A delivery to the pending input, checked as the decision it is: an
    /// answer, an approval or a rejection, a permission allowed or denied.
    /// Left to the control plane (`obsolete_input` and the like) when the
    /// request is not the one the task waits on.
    pub(crate) fn require_input_available(
        &self,
        record: &TaskRecord,
        request: &SubmitInputRequest,
    ) -> ProtocolResult<()> {
        let summary = self.summarize(record)?;
        let on_this_request = summary
            .runner
            .as_ref()
            .and_then(|runner| runner.pending_input.as_ref())
            .is_some_and(|pending| pending.id == request.pending_input_id);
        let Some(form) = waiting(&summary).filter(|_| on_this_request) else {
            return Ok(());
        };
        let delivery = &request.delivery;
        let allowed = delivery
            .permission_decision
            .as_ref()
            .is_some_and(|decision| decision.decision == PermissionDecisionKindDto::Allow);
        let action = match form.continuation {
            InputContinuationView::ApproveOutput
                if delivery.action == Some(HumanInputActionDto::Approve) =>
            {
                TaskActionId::Approve
            }
            InputContinuationView::ApproveOutput => TaskActionId::Reject,
            InputContinuationView::ResolvePermission if allowed => TaskActionId::AllowPermission,
            InputContinuationView::ResolvePermission => TaskActionId::DenyPermission,
            _ => TaskActionId::Answer,
        };
        match unavailable_reason(&summary, action) {
            Some(reason) => Err(ProtocolError::conflict("action_unavailable", reason)),
            None => Ok(()),
        }
    }

    /// A move in the queue, checked before the control plane sees it.
    pub(super) fn require_movable(
        &self,
        record: &TaskRecord,
        expected_generation: Option<u64>,
    ) -> ProtocolResult<()> {
        if expected_generation.is_some_and(|expected| expected != record.generation) {
            return Ok(());
        }
        let summary = self.summarize(record)?;
        match move_reason(&summary) {
            Some(reason) => Err(ProtocolError::conflict("task_not_queued", reason)),
            None => Ok(()),
        }
    }
}

// ---------------------------------------------------------------------
// The comment
// ---------------------------------------------------------------------

/// The delivery a comment is to the request the task waits on, and the
/// request's id (KTD4).
///
/// The owner's text never allows anything: at an approval and at a
/// permission it turns the request down with the text as the note.
fn comment_delivery(task: &TaskSummary, text: &str) -> Option<(String, HumanInputDeliveryDto)> {
    let form = waiting(task)?;
    let pending_id = task.runner.as_ref()?.pending_input.as_ref()?.id.clone();
    let text = text.to_string();
    let delivery = match form.continuation {
        // The agent asked: the text is the reply, in the same session.
        InputContinuationView::ResumeAgent => HumanInputDeliveryDto {
            values: serde_json::Map::from_iter([(
                "answer".to_string(),
                serde_json::Value::String(text),
            )]),
            ..HumanInputDeliveryDto::default()
        },
        InputContinuationView::ResolveOutput => HumanInputDeliveryDto {
            agent_message: Some(text),
            ..HumanInputDeliveryDto::default()
        },
        // The output is not approved: the agent resumes with the note.
        InputContinuationView::ApproveOutput => HumanInputDeliveryDto {
            comment: Some(text),
            action: Some(HumanInputActionDto::Resume),
            ..HumanInputDeliveryDto::default()
        },
        InputContinuationView::ResolvePermission => HumanInputDeliveryDto {
            permission_decision: Some(PermissionDecisionDto {
                denial_index: None,
                decision: PermissionDecisionKindDto::Deny,
                scope: None,
                pattern: None,
                message: Some(text),
            }),
            ..HumanInputDeliveryDto::default()
        },
        InputContinuationView::CompleteStep
        | InputContinuationView::EntryLimit
        | InputContinuationView::Unrecognized => return None,
    };
    Some((
        pending_id,
        HumanInputDeliveryDto {
            episode: Some(form.episode_key().to_string()),
            ..delivery
        },
    ))
}

/// The most characters a comment holds, as the chat of the conductor does.
const MAX_COMMENT_CHARS: usize = 4_000;
/// The most characters the key of a comment holds.
const MAX_COMMENT_KEY_CHARS: usize = 128;

impl ProtocolService {
    /// The owner's comment on a stopped task: the one entry point, whatever
    /// the stop is (KTD3). The server picks what it does by the stop (KTD4).
    pub fn submit_comment(
        &self,
        owner: &crate::orchestration::OwnerRef,
        task_id: &str,
        request: SubmitCommentRequest,
    ) -> ProtocolResult<SubmitCommentResponse> {
        let record = self.owned_task(owner, task_id)?;
        if request.idempotency_key.trim().is_empty() {
            return Err(ProtocolError::bad_request(
                "missing_idempotency_key",
                "a comment needs an idempotency key",
            ));
        }
        if request.idempotency_key.chars().count() > MAX_COMMENT_KEY_CHARS {
            return Err(ProtocolError::bad_request(
                "idempotency_key_too_long",
                format!("an idempotency key holds at most {MAX_COMMENT_KEY_CHARS} characters"),
            ));
        }
        let text = request.text.trim();
        if text.is_empty() {
            return Err(ProtocolError::bad_request(
                "empty_comment",
                "a comment needs a text",
            ));
        }
        if text.chars().count() > MAX_COMMENT_CHARS {
            return Err(ProtocolError::bad_request(
                "comment_too_long",
                format!("a comment holds at most {MAX_COMMENT_CHARS} characters"),
            ));
        }
        let comment_taken = |record: &TaskRecord| {
            record
                .resume_message_taken
                .contains(&request.idempotency_key)
        };
        let key_taken = |record: &TaskRecord| {
            record
                .inputs
                .iter()
                .any(|queued| queued.idempotency_key == request.idempotency_key)
                || comment_taken(record)
                || record
                    .resume_message
                    .as_ref()
                    .is_some_and(|message| message.key == request.idempotency_key)
        };
        if !key_taken(&record) {
            if request
                .expected_generation
                .is_some_and(|expected| expected != record.generation)
            {
                return Err(ProtocolError::conflict(
                    "stale_generation",
                    "the task changed since the comment was written",
                ));
            }
            self.require_available(&record, TaskActionId::Comment, None)?;
        }
        let summary = self.summarize(&record)?;
        let Some((pending_input_id, delivery)) = comment_delivery(&summary, text) else {
            // A pause, or a stop on a lost workload or a failed step:
            // nothing waits on an answer, so the comment waits on the
            // record for the runner of the next launch, and the task is
            // resumed (a retry repairs a resume that did not happen).
            if matches!(
                record.runner_state,
                RunnerState::Stopped | RunnerState::Interrupted | RunnerState::Unknown
            ) {
                // A comment a launch already took did its resume: a retry
                // of it must not undo a pause the owner asked for since.
                if comment_taken(&record) {
                    return Ok(SubmitCommentResponse {
                        task: summary,
                        replayed: true,
                    });
                }
                // A key already queued as the answer to a question is not
                // stored again: the retry only repairs the resume.
                let queued = record
                    .inputs
                    .iter()
                    .any(|queued| queued.idempotency_key == request.idempotency_key);
                let replayed = queued
                    || self.control.store_resume_message(
                        &record.task_id,
                        &request.idempotency_key,
                        text,
                    )?;
                if !replayed {
                    self.notify(&record.task_id);
                }
                self.resume_for_comment(&record, &request.idempotency_key)?;
                return Ok(SubmitCommentResponse {
                    task: self.summarize(&self.owned_task(owner, task_id)?)?,
                    replayed,
                });
            }
            // A retry of a comment already taken: the request it answered
            // is no longer pending.
            return if key_taken(&record) {
                Ok(SubmitCommentResponse {
                    task: summary,
                    replayed: true,
                })
            } else {
                Err(ProtocolError::conflict(
                    "action_unavailable",
                    comment_reason(&summary)
                        .unwrap_or_else(|| "the comment has nowhere to go".to_string()),
                ))
            };
        };
        let response = self.submit_input(
            owner,
            task_id,
            SubmitInputRequest {
                pending_input_id,
                idempotency_key: request.idempotency_key,
                delivery,
            },
        )?;
        let task = self.summarize(&self.owned_task(owner, task_id)?)?;
        Ok(SubmitCommentResponse {
            task,
            replayed: response.replayed,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use narsor_protocol::controller::{PanelFormKind, ResolvedActionSend, StepView};
    use serde_json::json;

    /// A summary in `runner_state`/`state`, as the server would serve it
    /// without a runner (so without the live-runner checks).
    fn summary(runner_state: &str, state: &str, holds_slot: bool) -> TaskSummary {
        serde_json::from_value(json!({
            "task_id": "task-1",
            "runner_state": runner_state,
            "state": state,
            "holds_slot": holds_slot,
            "generation": 1,
            "revision": 1,
            "rank": 0,
            "created_at": "2026-11-11T10:00:00Z",
            "queue_sequence": 1,
            "workflow_id": "wf",
            "workflow_version": 1,
            "launch_digest": "d",
            "environment_identity": "e",
            "archive": null,
            "observation": null,
            "runner": null,
            "controller": null,
            "inputs": [],
            "as_of": "2026-11-11T10:00:00Z"
        }))
        .expect("a summary")
    }

    fn step(id: &str, kind: StepKind) -> StepView {
        StepView {
            id: id.to_string(),
            label: id.to_string(),
            kind,
        }
    }

    fn offered(task: &TaskSummary, id: TaskActionId) -> Option<TaskActionOffer> {
        offer(task).into_iter().find(|offer| offer.id == id)
    }

    fn ids(task: &TaskSummary, surface: TaskActionSurface) -> Vec<TaskActionId> {
        offer(task)
            .into_iter()
            .filter(|offer| offer.surface == surface)
            .map(|offer| offer.id)
            .collect()
    }

    fn reason(task: &TaskSummary, id: TaskActionId) -> Option<String> {
        unavailable_reason(task, id)
    }

    /// A runner of a live task, in step `current` of `action_type`.
    fn runner(current: &str, action_type: &str) -> narsor_protocol::controller::RunnerView {
        serde_json::from_value(json!({
            "incarnation": "pod-1",
            "execution_status": "running",
            "execution_cursor": {
                "execution_id": "e",
                "current_state": current,
                "action_execution_id": null,
                "current_action_type": action_type
            },
            "event_cursor": 0,
            "pending_input": null,
            "safe_point": true,
            "observed_at": "2026-11-11T10:00:00Z",
            "received_at": "2026-11-11T10:00:00Z",
            "last_contact_at": null,
            "freshness": "live"
        }))
        .expect("a runner view")
    }

    #[test]
    fn resume_without_a_waiting_exit_and_interrupt_are_not_in_the_offer_but_keep_their_rule() {
        let task = summary("stopped", "paused", false);
        let ids: Vec<_> = offer(&task).into_iter().map(|offer| offer.id).collect();
        assert!(!ids.contains(&TaskActionId::Resume));
        assert!(!ids.contains(&TaskActionId::Interrupt));
        assert!(unavailable_reason(&task, TaskActionId::Resume).is_none());
    }

    #[test]
    fn the_summary_of_a_running_task_offers_pause_stop_clone_and_archive_in_the_panel() {
        // Covers AE1. Archive then passes the record's check of a terminal
        // state (`archive_reason`, D80), which a running task fails.
        let mut task = summary("running", "running", true);
        task.runner = Some(runner("review", "agent"));
        assert_eq!(
            ids(&task, TaskActionSurface::Panel),
            [
                TaskActionId::Pause,
                TaskActionId::Stop,
                TaskActionId::Clone,
                TaskActionId::Archive
            ]
        );
        for offer in offer(&task) {
            assert!(offer.available && offer.reason.is_none(), "{offer:?}");
        }
    }

    #[test]
    fn every_entry_is_described_and_every_leaf_sends_something() {
        let mut task = summary("stopped", "paused", true);
        task.steps = Some(vec![
            step("work", StepKind::Agent),
            step("lint", StepKind::Script),
        ]);
        fn check(offer: &TaskActionOffer) {
            assert!(
                offer.label.as_deref().is_some_and(|text| !text.is_empty()),
                "{offer:?}"
            );
            assert!(
                offer
                    .description
                    .as_deref()
                    .is_some_and(|text| !text.is_empty()),
                "{offer:?}"
            );
            match offer.kind {
                TaskActionKind::Submenu => {
                    assert!(!offer.children.is_empty(), "{offer:?}");
                    offer.children.iter().for_each(check);
                }
                _ if offer.surface == TaskActionSurface::Panel => {
                    let send = offer.send.as_ref().expect("a leaf of the panel sends");
                    let values: Vec<_> = offer
                        .fields
                        .iter()
                        .map(|field| {
                            let value = field.options.first().cloned().unwrap_or("x".into());
                            (field.name.clone(), value)
                        })
                        .collect();
                    send.resolve(&values).expect("a command this server knows");
                }
                _ => {}
            }
        }
        let offers = offer(&task);
        assert!(!offers.is_empty());
        offers.iter().for_each(check);
        let orders: Vec<_> = offers.iter().map(|offer| offer.order).collect();
        let mut sorted = orders.clone();
        sorted.sort_unstable();
        assert_eq!(orders, sorted, "in the order a client lists them");
    }

    #[test]
    fn the_environment_refresh_is_offered_only_where_no_workload_runs() {
        // Covers AE2: a running task is told to pause first.
        let stopped = summary("stopped", "paused", false);
        let refresh = offered(&stopped, TaskActionId::RefreshEnvironment).expect("offered");
        assert_eq!(refresh.label.as_deref(), Some("Refresh environment"));
        assert_eq!(refresh.send, Some(TaskActionSend::RefreshEnvironment));

        for (runner_state, state, holds_slot, refused_with) in [
            ("running", "running", true, "pause it"),
            ("pause_requested", "paused", true, "wait until it stops"),
            ("queued", "queued", true, "starts soon"),
            ("stopped", "finished", false, "finished"),
        ] {
            let task = summary(runner_state, state, holds_slot);
            assert!(
                offered(&task, TaskActionId::RefreshEnvironment).is_none(),
                "{runner_state}"
            );
            let reason = reason(&task, TaskActionId::RefreshEnvironment).expect("a reason");
            assert!(reason.contains(refused_with), "{runner_state}: {reason}");
        }
    }

    #[test]
    fn a_stopped_task_holds_no_slot_to_release() {
        let task = summary("stopped", "paused", false);
        assert!(offered(&task, TaskActionId::ReleaseSlot).is_none());
        assert_eq!(
            reason(&task, TaskActionId::ReleaseSlot).as_deref(),
            Some("the task does not hold a slot")
        );
    }

    #[test]
    fn a_stopped_task_that_still_holds_its_slot_offers_the_release() {
        let task = summary("stopped", "paused", true);
        let release = offered(&task, TaskActionId::ReleaseSlot).expect("offered");
        assert_eq!(release.label.as_deref(), Some("Release slot"));
        assert!(offered(&task, TaskActionId::Pause).is_none());
        assert!(offered(&task, TaskActionId::Stop).is_none());
    }

    #[test]
    fn a_working_task_has_no_wait_to_cut_short() {
        let task = summary("running", "running", true);
        assert!(offered(&task, TaskActionId::ReleaseSlot).is_none());
        assert_eq!(
            reason(&task, TaskActionId::ReleaseSlot).as_deref(),
            Some("the task does not wait for the operator")
        );
    }

    #[test]
    fn a_task_that_waits_for_the_owner_offers_the_release_when_the_server_says_so() {
        let mut task = summary("running", "human_needed", true);
        task.slot_release_pending = true;
        assert!(offered(&task, TaskActionId::ReleaseSlot).is_some());
    }

    #[test]
    fn selecting_a_step_is_a_submenu_of_the_steps_of_the_workflow() {
        // Covers AE2, AE3.
        let mut task = summary("stopped", "paused", false);
        assert!(offered(&task, TaskActionId::SelectStep).is_none());
        assert_eq!(
            reason(&task, TaskActionId::SelectStep).as_deref(),
            Some("the server did not give the steps of the workflow")
        );

        task.steps = Some(vec![
            step("work", StepKind::Agent),
            step("lint", StepKind::Script),
            step("end", StepKind::Terminal),
        ]);
        let select = offered(&task, TaskActionId::SelectStep).expect("offered");
        assert_eq!(select.kind, TaskActionKind::Submenu);
        assert_eq!(select.label.as_deref(), Some("Change step"));
        let labels: Vec<_> = select
            .children
            .iter()
            .map(|child| child.label.as_deref().unwrap_or_default())
            .collect();
        assert_eq!(labels, ["work", "lint", "end"], "every step, none left out");

        let agent = &select.children[0];
        assert_eq!(agent.fields.len(), 1);
        assert_eq!(agent.fields[0].name, COMMENT_FIELD);
        assert!(!agent.fields[0].required, "the comment is optional");
        assert!(
            select.children[1].fields.is_empty(),
            "a script has no field"
        );

        let running = summary("running", "running", true);
        assert!(offered(&running, TaskActionId::SelectStep).is_none());
        let queued = summary("queued", "queued", false);
        assert!(offered(&queued, TaskActionId::SelectStep).is_none());
    }

    #[test]
    fn a_profile_step_is_offered_with_its_kind() {
        let mut task = summary("stopped", "paused", false);
        task.steps = Some(vec![
            step("profile", StepKind::Profile),
            step("work", StepKind::Agent),
        ]);

        let select = offered(&task, TaskActionId::SelectStep).expect("offered");

        let options: Vec<_> = select
            .options
            .iter()
            .map(|option| (option.label.as_str(), option.description.as_deref()))
            .collect();
        assert_eq!(
            options,
            [("profile", Some("profile")), ("work", Some("agent"))]
        );
        assert!(select.children.iter().all(|child| child.fields.len() == 1));
    }

    #[test]
    fn a_restart_of_a_stopped_task_is_for_a_script_step_only() {
        let mut task = summary("stopped", "paused", false);
        task.steps = Some(vec![step("work", StepKind::Script)]);
        task.runner = Some(runner("work", "script"));
        let restart = offered(&task, TaskActionId::Restart).expect("offered");
        assert_eq!(
            restart.send.unwrap().resolve(&[]),
            Ok(narsor_protocol::controller::ResolvedActionSend::Operator(
                OperatorCommand::RestartStep {
                    note: None,
                    failure_key: None
                }
            ))
        );

        task.steps = Some(vec![step("work", StepKind::Agent)]);
        task.runner = Some(runner("work", "agent"));
        assert!(offered(&task, TaskActionId::Restart).is_none());

        let interrupted = summary("interrupted", "error", false);
        let restart = offered(&interrupted, TaskActionId::Restart).expect("offered");
        assert_eq!(
            restart.send.unwrap().resolve(&[]),
            Ok(narsor_protocol::controller::ResolvedActionSend::Owner(
                OwnerCommand::Start
            ))
        );
    }

    /// A live task that waits on a request with `continuation`.
    fn waiting_on(continuation: &str) -> TaskSummary {
        let mut task = summary("running", "human_needed", true);
        let mut runner = runner("review", "human");
        runner.pending_input = Some(
            serde_json::from_value(json!({
                "id": "episode-1",
                "attempt_id": null,
                "form": {
                    "execution_id": "e",
                    "state_id": "review",
                    "action_execution_id": "act-1",
                    "instruction": "Review it",
                    "continuation": continuation,
                    "episode": "episode-1",
                    "requested_at": "2026-11-11T10:00:00Z"
                }
            }))
            .expect("a pending input"),
        );
        task.runner = Some(runner);
        task.attention = vec![serde_json::from_value(json!({
            "kind": "question",
            "since": "2026-11-11T10:00:00Z",
            "waiting_id": "episode-1"
        }))
        .expect("an attention item")];
        task
    }

    #[test]
    fn a_gate_that_waits_is_restarted_by_the_runner_but_an_agent_question_is_not() {
        // R16: the restart of a waiting gate is the runner's command.
        let gate = waiting_on("complete_step");
        let restart = offered(&gate, TaskActionId::Restart).expect("offered");
        assert_eq!(
            restart.send.unwrap().resolve(&[]),
            Ok(narsor_protocol::controller::ResolvedActionSend::Operator(
                OperatorCommand::RestartStep {
                    note: None,
                    failure_key: None
                }
            ))
        );

        let question = waiting_on("resume_agent");
        assert!(offered(&question, TaskActionId::Restart).is_none());
    }

    #[test]
    fn an_ordered_exit_is_named_by_the_stop_that_cancels_it_and_the_resume_that_takes_it() {
        // Covers R6, R9: *Continue* only where a resume has an exit to take.
        let exit = |waits_for_resume| {
            Some(GateExitView {
                choice: Some("check_feedback".to_string()),
                author: "person".to_string(),
                waits_for_resume,
            })
        };
        let mut running = waiting_on("complete_step");
        let stop = offered(&running, TaskActionId::Stop).expect("offered");
        assert!(!stop.description.as_deref().unwrap().contains("Cancels"));
        running.ordered_exit = exit(false);
        let stop = offered(&running, TaskActionId::Stop).expect("offered");
        assert!(stop
            .description
            .as_deref()
            .unwrap()
            .contains("Cancels the exit \"check_feedback\""));
        assert!(offered(&running, TaskActionId::Resume).is_none());

        let mut stopped = waiting_on("complete_step");
        stopped.runner_state = RunnerState::Stopped;
        stopped.state = TaskState::Paused;
        assert!(offered(&stopped, TaskActionId::Restart).is_some());
        assert!(offered(&stopped, TaskActionId::Resume).is_none());
        stopped.ordered_exit = exit(true);
        let resume = offered(&stopped, TaskActionId::Resume).expect("offered");
        assert!(resume
            .description
            .as_deref()
            .unwrap()
            .contains("\"check_feedback\""));
        assert_eq!(
            resume.send.unwrap().resolve(&[]),
            Ok(narsor_protocol::controller::ResolvedActionSend::Owner(
                OwnerCommand::Resume
            ))
        );
    }

    #[test]
    fn pause_cancels_a_planned_usage_resume_of_a_stopped_task() {
        let mut task = summary("stopped", "paused", true);
        assert!(reason(&task, TaskActionId::Pause).is_some());
        task.pause_reason = Some(PauseReason::UsageLimit {
            harness: "claude".to_string(),
            resumes_at: chrono::Utc::now(),
        });
        assert_eq!(reason(&task, TaskActionId::Pause), None);
    }

    #[test]
    fn a_stopping_gate_takes_no_answer_until_it_is_stopped() {
        // (continuation, owner_stop, runner_state, refused)
        let rows = [
            ("complete_step", true, "pause_requested", true),
            ("complete_step", true, "stopped", false),
            ("complete_step", false, "pause_requested", false),
            ("resume_agent", true, "pause_requested", false),
        ];
        for (continuation, owner_stop, state, refused) in rows {
            let mut task = waiting_on(continuation);
            task.owner_stop = owner_stop;
            task.runner_state = serde_json::from_value(json!(state)).unwrap();
            assert_eq!(
                reason(&task, TaskActionId::Answer).as_deref(),
                refused.then_some("the task is stopping; choose again once it is stopped"),
                "{continuation} stop={owner_stop} {state}"
            );
        }
        // A decision the gate never takes keeps its own reason.
        let mut task = waiting_on("complete_step");
        task.owner_stop = true;
        task.runner_state = RunnerState::PauseRequested;
        assert_eq!(
            reason(&task, TaskActionId::Approve).as_deref(),
            Some("the task does not wait for an approval")
        );
    }

    #[test]
    fn owner_stop_is_on_the_wire_only_while_it_holds() {
        let mut task = summary("pause_requested", "paused", true);
        assert!(!task.owner_stop, "a summary without the field reads false");
        assert!(serde_json::to_value(&task)
            .unwrap()
            .get("owner_stop")
            .is_none());
        task.owner_stop = true;
        assert_eq!(serde_json::to_value(&task).unwrap()["owner_stop"], true);
    }

    #[test]
    fn a_pausing_task_cannot_be_paused_again_but_can_be_stopped() {
        let task = summary("pause_requested", "paused", true);
        assert_eq!(
            reason(&task, TaskActionId::Pause).as_deref(),
            Some("the task is already pausing")
        );
        // No runner reported in this summary, so only that stops the offer.
        assert_eq!(
            reason(&task, TaskActionId::Stop).as_deref(),
            Some("the runner has not reported yet")
        );
    }

    #[test]
    fn a_queued_task_cannot_be_paused_stopped_or_asked_for_a_step() {
        let task = summary("queued", "queued", false);
        for id in [
            TaskActionId::Pause,
            TaskActionId::Stop,
            TaskActionId::SelectStep,
        ] {
            assert!(offered(&task, id).is_none(), "{id:?}");
        }
    }

    #[test]
    fn stop_and_archive_are_marked_irreversible() {
        let mut task = summary("running", "running", true);
        task.runner = Some(runner("review", "agent"));
        let stop = offered(&task, TaskActionId::Stop).expect("offered");
        assert!(stop.irreversible);
        assert!(stop
            .description
            .as_deref()
            .is_some_and(|text| text.contains("\"review\"")));
        assert!(offered(&task, TaskActionId::Archive).unwrap().irreversible);
        assert!(!offered(&task, TaskActionId::Pause).unwrap().irreversible);
    }

    #[test]
    fn the_conversation_actions_are_offered_apart_from_the_panel() {
        let task = summary("stopped", "paused", false);
        let comment = offered(&task, TaskActionId::Comment).expect("a comment in a pause");
        assert_eq!(comment.surface, TaskActionSurface::Conversation);
        assert!(comment.effect.is_some());
        assert!(!ids(&task, TaskActionSurface::Panel).contains(&TaskActionId::Comment));
    }

    /// A stopped task whose runner is no longer heard from, in state
    /// `review` with `exits` (and no override, as the server serves it).
    fn stopped_with_exits(exits: &[(&str, &str)]) -> TaskSummary {
        let mut task = summary("stopped", "paused", false);
        let mut silent = runner("review", "agent");
        silent.freshness = narsor_protocol::controller::Freshness::Stale;
        task.runner = Some(silent);
        task.manual_transitions = Some(TransitionOffer {
            from_state: "review".to_string(),
            exits: exits
                .iter()
                .map(
                    |(label, target)| narsor_protocol::controller::TransitionExit {
                        label: label.to_string(),
                        target: target.to_string(),
                        description: None,
                    },
                )
                .collect(),
            override_allowed: false,
            override_targets: Vec::new(),
        });
        task
    }

    #[test]
    fn a_stopped_task_offers_the_exit_choice_even_without_a_live_runner() {
        let task = stopped_with_exits(&[("done", "completed")]);

        let menu = offered(&task, TaskActionId::Transition).expect("offered when stopped");

        assert_eq!(menu.label.as_deref(), Some("Choose exit"));
        let labels: Vec<_> = menu
            .children
            .iter()
            .map(|child| child.label.clone())
            .collect();
        assert_eq!(labels, [Some("done → completed".to_string())]);
    }

    #[test]
    fn a_finished_task_has_no_exit_to_choose() {
        let task = stopped_with_exits(&[]);

        assert!(reason(&task, TaskActionId::Transition).is_some());
        assert!(offered(&task, TaskActionId::Transition).is_none());
    }

    /// A running agent in `review` with the exits of `exits` and a forced
    /// jump the workflow allows.
    fn running_with_override(exits: &[(&str, &str)]) -> TaskSummary {
        let mut task = summary("running", "running", true);
        task.runner = Some(runner("review", "agent"));
        let mut offer = stopped_with_exits(exits).manual_transitions.unwrap();
        offer.override_allowed = true;
        offer.override_targets = vec!["plan".to_string(), "merge".to_string()];
        task.manual_transitions = Some(offer);
        task
    }

    #[test]
    fn the_exit_choice_lists_the_declared_exits_and_no_forced_jump() {
        let task = running_with_override(&[("approve", "merge"), ("abandon", "cancelled")]);

        let menu = offered(&task, TaskActionId::Transition).expect("offered");

        assert_eq!(menu.kind, TaskActionKind::Submenu);
        let labels: Vec<_> = menu
            .children
            .iter()
            .filter_map(|c| c.label.clone())
            .collect();
        assert_eq!(labels, ["approve → merge", "abandon → cancelled"]);
        assert!(menu.children.iter().all(|child| !child.irreversible));
    }

    #[test]
    fn a_state_with_only_a_forced_jump_has_no_exit_choice_but_keeps_the_send_rule() {
        let task = running_with_override(&[]);

        assert!(offered(&task, TaskActionId::Transition).is_none());
        let panel = super::super::task_panel(&task).expect("a panel offer");
        assert!(panel
            .forms
            .iter()
            .all(|form| form.kind != PanelFormKind::Action));
        // The send is still allowed, so `task transition --override` works.
        assert!(unavailable_reason(&task, TaskActionId::Transition).is_none());
    }

    #[test]
    fn a_task_with_a_panel_of_its_own_has_no_exit_choice() {
        let mut task = stopped_with_exits(&[("done", "completed")]);
        task.attention = vec![serde_json::from_value(json!({
            "kind": "failed_step",
            "since": "2026-11-11T10:00:00Z",
            "waiting_id": "x"
        }))
        .expect("an attention item")];

        assert!(offered(&task, TaskActionId::Transition).is_none());
    }

    #[test]
    fn the_action_form_of_the_panel_has_one_choice_per_exit_worded_like_the_menu() {
        let task = stopped_with_exits(&[("done", "completed"), ("abandon", "cancelled")]);

        let menu = offered(&task, TaskActionId::Transition).expect("offered");
        let panel = super::super::task_panel(&task).expect("a panel offer");
        let form = panel
            .forms
            .iter()
            .find(|form| form.kind == PanelFormKind::Action)
            .expect("an action form");

        assert_eq!(form.choices.len(), menu.children.len());
        for (choice, child) in form.choices.iter().zip(&menu.children) {
            assert_eq!(Some(&choice.label), child.label.as_ref());
            assert_eq!(choice.description, child.description);
        }
    }

    #[test]
    fn a_wait_for_the_choice_of_an_output_offers_the_exit_choice_and_its_own_form() {
        let mut task = waiting_on("complete_step");
        task.manual_transitions = stopped_with_exits(&[("answered", "plan")]).manual_transitions;

        assert!(offered(&task, TaskActionId::Transition).is_some());
        let panel = super::super::task_panel(&task).expect("a panel offer");
        let form = panel
            .forms
            .iter()
            .find(|form| form.kind == PanelFormKind::Action)
            .expect("the wait's action form");
        assert!(form.definition.is_some());
    }

    #[test]
    fn an_archived_task_offers_only_clone_in_the_panel() {
        let task = summary("archived", "archived", false);
        assert_eq!(ids(&task, TaskActionSurface::Panel), [TaskActionId::Clone]);
        let clone = offered(&task, TaskActionId::Clone).expect("offered");
        assert_eq!(clone.send, Some(TaskActionSend::Clone));
        assert!(!clone.irreversible && clone.fields.is_empty());
    }

    #[test]
    fn an_older_server_summary_reads_with_the_new_fields_empty() {
        let task = summary("running", "running", true);
        assert!(!task.slot_release_pending);
        assert!(task.steps.is_none());
        let unknown: TaskActionId = serde_json::from_value(json!("something_new")).unwrap();
        assert_eq!(unknown, TaskActionId::Unrecognized);
    }

    /// A service over a real control plane in `root`, and a task of it in
    /// `runner_state`, without a runner.
    fn service_and_record(
        root: &std::path::Path,
        runner_state: RunnerState,
    ) -> (ProtocolService, TaskRecord) {
        use crate::domain::{
            GitIdentity, ResolvedEnvironment, ResourceProfile, TaskId, TaskLaunchSpec,
            TaskRepository, TaskRepositorySource, TaskWorkspace,
        };
        use crate::orchestration::{ControlPlane, NewTask, OwnerRef};
        let workspace = TaskWorkspace::single(TaskRepository::new(
            "narsor",
            TaskRepositorySource::Git(Box::new(GitIdentity {
                repository: Some("narsor".to_string()),
                remote_url: "https://example.com/narsor.git".to_string(),
                commit: "614c3a8".repeat(5) + "abcde",
                git_ref: None,
                ref_origin: None,
                credential: None,
            })),
        ));
        let spec = TaskLaunchSpec::new(
            "steps",
            1,
            json!({}),
            workspace,
            ResolvedEnvironment::harness_only("claude-code"),
            ResourceProfile::new(1000, 2048),
        );
        let spec = spec
            .with_definition(&crate::workflow::load_from_str(STEPS).unwrap())
            .unwrap();
        let control = ControlPlane::new(crate::persistence::ServerStatePaths::new(root));
        let mut record = control
            .create_task(NewTask::new(
                TaskId::parse("task-1").unwrap(),
                OwnerRef::new("oidc:https://issuer|owner"),
                spec,
            ))
            .unwrap();
        record.runner_state = runner_state;
        let service = ProtocolService::new(
            control,
            std::sync::Arc::new(
                crate::controller_protocol::service::test_launches::NoLaunches::empty(),
            ),
        );
        (service, record)
    }

    /// The sealed workflow of [`service_and_record`]: two steps and two
    /// terminal states, one of them the end of a cancelled run.
    const STEPS: &str = r#"
schema: v2
name: steps
version: 1
states:
  work:
    action:
      type: script
      command: "true"
    exit: { next: check }
  check:
    action:
      type: script
      command: "true"
    choices:
      passed: { next: completed }
      dropped: { next: cancelled }
  completed: {}
  cancelled: {}
terminal_states: { completed: completed, cancelled: cancelled }
"#;

    /// `record` as its runner last reported it: `status` in `state`.
    fn reported(mut record: TaskRecord, status: &str, state: &str) -> TaskRecord {
        record.runner = Some(crate::orchestration::RunnerObservation {
            incarnation: "pod-1".to_string(),
            launch_generation: record.generation,
            snapshot: serde_json::from_value(json!({
                "snapshot_sequence": 1,
                "execution_status": status,
                "execution_cursor": {
                    "execution_id": "e",
                    "current_state": state,
                    "action_execution_id": null
                },
                "event_cursor": 0,
                "observed_at": "2026-11-20T10:00:00Z"
            }))
            .expect("a snapshot"),
            received_at: chrono::Utc::now(),
            safe_point_generation: None,
            timeline_digest: None,
        });
        record
    }

    /// A fresh state root for one test.
    fn temp_root() -> std::path::PathBuf {
        let root = std::env::temp_dir().join(format!("narsor-actions-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        root
    }

    /// The code and the message of a conflict; panics on anything else.
    fn conflict(result: ProtocolResult<()>) -> (&'static str, String) {
        match result {
            Err(ProtocolError::Conflict { code, message }) => (code, message),
            other => panic!("expected a conflict, got {other:?}"),
        }
    }

    #[test]
    fn a_send_of_an_action_no_longer_allowed_is_refused_with_its_reason() {
        // Covers AE5: the offer hides what cannot be done, so this check is
        // what stops a client that drew an older offer.
        let root = std::env::temp_dir().join(format!("narsor-actions-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let (service, record) = service_and_record(&root, RunnerState::Queued);
        let summary = service.summarize(&record).unwrap();
        let expected = unavailable_reason(&summary, TaskActionId::Pause).expect("a reason");

        let (code, message) = conflict(service.require_available(
            &record,
            TaskActionId::Pause,
            Some(record.generation),
        ));
        assert_eq!(code, "action_unavailable");
        assert_eq!(message, expected);
        assert!(!message.is_empty());

        // A task that moved on is the control plane's `stale_generation`.
        assert!(service
            .require_available(&record, TaskActionId::Pause, Some(record.generation + 1))
            .is_ok());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn an_owner_command_no_longer_allowed_is_refused_with_its_reason() {
        let root = std::env::temp_dir().join(format!("narsor-actions-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        // A running task that does not wait for the operator: the lifecycle
        // takes the release, the offer does not.
        let (service, record) = service_and_record(&root, RunnerState::Running);
        let summary = service.summarize(&record).unwrap();
        let expected = unavailable_reason(&summary, TaskActionId::ReleaseSlot).expect("a reason");

        let (code, message) = conflict(service.require_owner_command_available(
            &record,
            OwnerCommand::ReleaseSlot,
            None,
        ));
        assert_eq!(code, "action_unavailable");
        assert_eq!(message, expected);

        // A command the lifecycle refuses is left to the control plane.
        let mut queued = record.clone();
        queued.runner_state = RunnerState::Queued;
        assert!(service
            .require_owner_command_available(&queued, OwnerCommand::Pause, None)
            .is_ok());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn archive_is_offered_and_taken_only_at_a_terminal_state_of_the_workflow() {
        // Covers AE1: the offer and the dispatch agree in every case.
        // A task with no execution whose runner was never ready never ran a
        // step: nothing of the workflow is cut by its archive (#118, #308).
        // A runner that was ready and then lost may hold work (AC2).
        let cases: [(&str, RunnerState, bool, Option<(&str, &str)>, bool); 9] = [
            (
                "completed in a terminal state",
                RunnerState::Stopped,
                false,
                Some(("completed", "completed")),
                true,
            ),
            (
                "waiting for input",
                RunnerState::Running,
                false,
                Some(("input_needed", "work")),
                false,
            ),
            (
                "running",
                RunnerState::Running,
                false,
                Some(("running", "work")),
                false,
            ),
            (
                "queued, no execution",
                RunnerState::Queued,
                false,
                None,
                true,
            ),
            (
                "never started (interrupted, no execution)",
                RunnerState::Interrupted,
                false,
                None,
                true,
            ),
            (
                "never started (unknown, no execution)",
                RunnerState::Unknown,
                false,
                None,
                true,
            ),
            (
                "runner was ready, then lost (interrupted, no execution)",
                RunnerState::Interrupted,
                true,
                None,
                false,
            ),
            (
                "stopped mid-workflow",
                RunnerState::Stopped,
                false,
                Some(("paused", "check")),
                false,
            ),
            (
                "failed step in a non-terminal state",
                RunnerState::Stopped,
                false,
                Some(("failed", "work")),
                false,
            ),
        ];
        for (name, runner_state, ready, report, archivable) in cases {
            let root = temp_root();
            let (service, mut record) = service_and_record(&root, runner_state);
            if ready {
                record.running_since = Some(chrono::Utc::now());
            }
            let record = match report {
                Some((status, state)) => reported(record, status, state),
                None => record,
            };

            let served = service.summarize(&record).unwrap();
            let dispatch =
                service.require_owner_command_available(&record, OwnerCommand::Archive, None);

            let offered = served
                .actions
                .iter()
                .flatten()
                .any(|offer| offer.id == TaskActionId::Archive);
            assert_eq!(offered, archivable, "{name}");
            if archivable {
                assert!(dispatch.is_ok(), "{name}: {dispatch:?}");
            } else {
                let (code, message) = conflict(dispatch);
                assert_eq!(code, "action_unavailable", "{name}");
                assert_eq!(Some(message), archive_reason(&record), "{name}");
            }
            let _ = std::fs::remove_dir_all(&root);
        }
    }

    #[test]
    fn a_failed_provisioning_offers_only_start_again_clone_and_archive_and_each_is_accepted() {
        // #308: the backend refused the workload before any execution
        // existed. Only actions that can work are offered, each described,
        // and the send of each one is accepted (archive too: #118).
        let root = temp_root();
        let (service, record) = service_and_record(&root, RunnerState::Interrupted);
        let served = service.summarize(&record).unwrap();
        assert!(
            served
                .attention
                .iter()
                .any(|item| item.kind == AttentionKind::ProvisioningFailed),
            "the task reads as a failed provisioning"
        );

        let actions = served.actions.clone().unwrap_or_default();
        let ids: Vec<_> = actions.iter().map(|offer| offer.id).collect();
        assert_eq!(
            ids,
            [
                TaskActionId::Restart,
                TaskActionId::Clone,
                TaskActionId::Archive
            ]
        );
        for offer in &actions {
            assert!(
                offer
                    .description
                    .as_deref()
                    .is_some_and(|text| !text.is_empty()),
                "{offer:?}"
            );
            assert!(
                service
                    .require_available(&record, offer.id, Some(record.generation))
                    .is_ok(),
                "{offer:?}"
            );
        }
        assert!(service
            .require_owner_command_available(&record, OwnerCommand::Archive, None)
            .is_ok());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn start_again_promises_a_new_environment_only_where_the_start_refreshes_it() {
        // #308: an Unknown task with no execution reads as a failed
        // provisioning too, but its environment is not refreshed (the
        // controller cannot see its workload), so its Start again must not
        // say so.
        for (runner_state, refreshes) in [
            (RunnerState::Interrupted, true),
            (RunnerState::Unknown, false),
        ] {
            let root = temp_root();
            let (service, record) = service_and_record(&root, runner_state);
            let served = service.summarize(&record).unwrap();
            assert!(
                served
                    .attention
                    .iter()
                    .any(|item| item.kind == AttentionKind::ProvisioningFailed),
                "{runner_state:?}"
            );

            let restart = served
                .actions
                .iter()
                .flatten()
                .find(|offer| offer.id == TaskActionId::Restart)
                .expect("Start again is offered");
            let promises_refresh = restart
                .description
                .as_deref()
                .is_some_and(|text| text.contains("environment"));
            assert_eq!(promises_refresh, refreshes, "{runner_state:?}");
            let _ = std::fs::remove_dir_all(&root);
        }
    }

    #[test]
    fn a_runner_lost_after_it_was_ready_is_not_a_failed_provisioning_and_keeps_its_environment() {
        // #308, AC2: an interrupted task with no execution failed its
        // provisioning only if no runner of the launch was ready. A runner
        // lost after it was ready is a lost runner: no Failed provisioning
        // attention, and its Start again neither promises nor requests a new
        // environment.
        for (ready, provisioning_failed) in [(false, true), (true, false)] {
            let root = temp_root();
            let (service, mut record) = service_and_record(&root, RunnerState::Interrupted);
            if ready {
                record.running_since = Some(chrono::Utc::now());
            }
            let record = stored(&service, record);

            let served = service.summarize(&record).unwrap();
            let reads_as_failed = served
                .attention
                .iter()
                .any(|item| item.kind == AttentionKind::ProvisioningFailed);
            let promises_refresh = served
                .actions
                .iter()
                .flatten()
                .find(|offer| offer.id == TaskActionId::Restart)
                .expect("Start again is offered")
                .description
                .as_deref()
                .is_some_and(|text| text.contains("environment"));
            service
                .command(
                    &record.owner,
                    "task-1",
                    narsor_protocol::controller::OwnerCommandRequest {
                        command: OwnerCommand::Start,
                        idempotency_key: "start-again".to_string(),
                        expected_generation: Some(record.generation),
                        force: false,
                    },
                )
                .unwrap_or_else(|error| panic!("ready {ready}: {error:?}"));
            let refresh_requested = service
                .control
                .task(&record.task_id)
                .unwrap()
                .environment_refresh_requested
                .is_some();

            assert_eq!(reads_as_failed, provisioning_failed, "ready {ready}");
            assert_eq!(promises_refresh, provisioning_failed, "ready {ready}");
            assert_eq!(refresh_requested, provisioning_failed, "ready {ready}");
            let _ = std::fs::remove_dir_all(&root);
        }
    }

    #[test]
    fn a_run_moved_by_hand_to_a_terminal_cancelled_state_can_be_archived() {
        // Covers AE2: a stuck task reaches a terminal state by a manual
        // transition; the runner then reports the run cancelled there.
        let root = temp_root();
        let (service, record) = service_and_record(&root, RunnerState::Stopped);
        let record = reported(record, "cancelled", "cancelled");

        let served = service.summarize(&record).unwrap();

        assert!(served
            .actions
            .iter()
            .flatten()
            .any(|offer| offer.id == TaskActionId::Archive));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_repeated_archive_of_an_archiving_task_is_answered_not_refused() {
        // The control plane took an archive of a queued task (its own path,
        // without the offer); the owner's retry of that key gets its
        // receipt, and a new key converges on the archival task.
        let root = temp_root();
        let (service, record) = service_and_record(&root, RunnerState::Queued);
        let accepted = service
            .control
            .command(
                &record.task_id,
                crate::orchestration::CommandRequest {
                    command: OwnerCommand::Archive,
                    idempotency_key: "archive-1".to_string(),
                    expected_generation: None,
                    actor: crate::orchestration::CommandActor::Owner,
                    force: false,
                },
            )
            .unwrap();
        let owner = record.owner.clone();
        let send = |key: &str| {
            service.command(
                &owner,
                record.task_id.as_str(),
                narsor_protocol::controller::OwnerCommandRequest {
                    command: OwnerCommand::Archive,
                    idempotency_key: key.to_string(),
                    expected_generation: None,
                    force: false,
                },
            )
        };

        let retry = send("archive-1").expect("the stored receipt");
        let again = send("archive-2").expect("a converging archive");

        assert!(retry.replayed);
        assert_eq!(retry.receipt, accepted.receipt);
        assert!(again.task.runner_state.is_archival());
        let _ = std::fs::remove_dir_all(&root);
    }

    /// `record` written back to the store, so a command reads it.
    fn stored(service: &ProtocolService, mut record: TaskRecord) -> TaskRecord {
        service
            .control
            .store()
            .save_task(
                &mut record,
                crate::orchestration::store::TimelineWrite::Keep,
            )
            .unwrap();
        record
    }

    /// The owner's archive of `task-1`, by force or not, under `key`.
    fn archive_request(key: &str, force: bool) -> narsor_protocol::controller::OwnerCommandRequest {
        narsor_protocol::controller::OwnerCommandRequest {
            command: OwnerCommand::Archive,
            idempotency_key: key.to_string(),
            expected_generation: None,
            force,
        }
    }

    #[test]
    fn a_forced_archive_is_taken_in_every_state_the_offer_refuses() {
        // Covers AE1, AE2: no runner answers in any case, and the forced
        // archive does not need one. The same archive without force is
        // still refused with the D80 reason. A task that never started
        // (queued, or a failed provisioning) is not here: its plain archive
        // is accepted (#118, #308).
        let cases: [(&str, RunnerState, Option<(&str, &str)>, bool); 6] = [
            (
                "running with a runner that does not answer",
                RunnerState::Running,
                Some(("running", "work")),
                true,
            ),
            (
                "waiting for input",
                RunnerState::Running,
                Some(("input_needed", "work")),
                true,
            ),
            (
                "stopped",
                RunnerState::Stopped,
                Some(("paused", "check")),
                true,
            ),
            (
                "failed",
                RunnerState::Stopped,
                Some(("failed", "work")),
                true,
            ),
            (
                "interrupted",
                RunnerState::Interrupted,
                Some(("running", "work")),
                true,
            ),
            (
                "unknown",
                RunnerState::Unknown,
                Some(("unknown", "work")),
                true,
            ),
        ];
        for (name, runner_state, report, resources) in cases {
            let root = temp_root();
            let (service, mut record) = service_and_record(&root, runner_state);
            record.resources_may_exist = resources;
            let record = match report {
                Some((status, state)) => reported(record, status, state),
                None => record,
            };
            let record = stored(&service, record);
            let owner = record.owner.clone();

            let refused = service.command(&owner, "task-1", archive_request("plain", false));
            let forced = service
                .command(&owner, "task-1", archive_request("forced", true))
                .unwrap_or_else(|error| panic!("{name}: {error:?}"));

            match refused {
                Err(ProtocolError::Conflict { code, message }) => {
                    assert_eq!(code, "action_unavailable", "{name}");
                    assert_eq!(Some(message), archive_reason(&record), "{name}");
                }
                other => panic!("{name}: the plain archive was not refused: {other:?}"),
            }
            let expected = if resources {
                RunnerState::Archiving
            } else {
                RunnerState::Archived
            };
            assert_eq!(forced.task.runner_state, expected, "{name}");
            let after = service.control.task(&record.task_id).unwrap();
            assert!(
                after.archive.as_ref().is_some_and(|archive| archive.forced),
                "{name}"
            );
            let outcome = crate::controller_protocol::service::tasks::archived_run_totals(&after)
                .and_then(|totals| totals.outcome)
                .expect("an outcome");
            assert!(outcome.forced, "{name}");
            let _ = std::fs::remove_dir_all(&root);
        }
    }

    #[test]
    fn a_forced_archive_of_another_owners_task_is_not_found() {
        // Covers AE6.
        let root = temp_root();
        let (service, record) = service_and_record(&root, RunnerState::Stopped);
        let record = stored(&service, record);

        let answer = service.command(
            &crate::orchestration::OwnerRef::new("oidc:https://issuer|someone-else"),
            "task-1",
            archive_request("forced", true),
        );

        assert!(matches!(answer, Err(ProtocolError::NotFound)), "{answer:?}");
        let after = service.control.task(&record.task_id).unwrap();
        assert_eq!(after.revision, record.revision);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn force_with_another_command_is_refused_and_changes_nothing() {
        let root = temp_root();
        let (service, record) = service_and_record(&root, RunnerState::Running);
        let record = stored(&service, reported(record, "running", "work"));

        let answer = service.command(
            &record.owner,
            "task-1",
            narsor_protocol::controller::OwnerCommandRequest {
                command: OwnerCommand::Pause,
                idempotency_key: "pause".to_string(),
                expected_generation: None,
                force: true,
            },
        );

        match answer {
            Err(ProtocolError::BadRequest { code, .. }) => {
                assert_eq!(code, "force_not_applicable")
            }
            other => panic!("expected a bad request, got {other:?}"),
        }
        let after = service.control.task(&record.task_id).unwrap();
        assert_eq!(after.commands.len(), record.commands.len());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_forced_repeat_of_an_archiving_task_converges_without_marking_it() {
        let root = temp_root();
        let (service, mut record) = service_and_record(&root, RunnerState::Stopped);
        record.resources_may_exist = true;
        let record = stored(&service, reported(record, "completed", "completed"));
        let owner = record.owner.clone();
        service
            .command(&owner, "task-1", archive_request("plain", false))
            .expect("a normal archive at a terminal state");
        let before = service.control.task(&record.task_id).unwrap();

        let again = service
            .command(&owner, "task-1", archive_request("forced", true))
            .expect("a converging archive");

        assert_eq!(again.task.runner_state, RunnerState::Archiving);
        let after = service.control.task(&record.task_id).unwrap();
        assert!(!after.archive.as_ref().expect("a tombstone").forced);
        assert_eq!(after.commands.len(), before.commands.len() + 1);
        let outcome = crate::controller_protocol::service::tasks::archived_run_totals(&after)
            .and_then(|totals| totals.outcome)
            .expect("an outcome");
        assert!(!outcome.forced);
        let _ = std::fs::remove_dir_all(&root);
    }

    // -----------------------------------------------------------------
    // The comment after a lost workload or a failed step
    // -----------------------------------------------------------------

    /// A task in `state`/`runner_state` whose runner last reported the
    /// execution `execution`, `resumable` saying whether its step's session
    /// can be continued; no runner view when `execution` is `None`.
    fn stopped(
        runner_state: &str,
        state: &str,
        execution: Option<ExecutionStatusDto>,
        resumable: bool,
    ) -> TaskSummary {
        let mut task = summary(runner_state, state, false);
        task.runner = execution.map(|status| {
            let mut view = runner("work", "agent");
            view.execution_status = status;
            view.agent_session_resumable = resumable;
            view
        });
        task
    }

    #[test]
    fn the_comment_is_offered_after_a_lost_workload_or_a_failed_step_and_nowhere_new() {
        use ExecutionStatusDto::{Completed, Failed, Paused, Running, Unknown, WaitingForEvent};
        let rows = [
            ("stopped", "paused", Some(Paused), true),
            ("interrupted", "paused", Some(Running), true),
            ("interrupted", "error", Some(Running), true),
            ("unknown", "error", Some(Unknown), true),
            ("unknown", "error", None, true),
            // A lost or unknown workload whose execution waits for an event or
            // has ended cannot take a comment.
            ("interrupted", "paused", Some(WaitingForEvent), false),
            ("interrupted", "error", Some(Completed), false),
            ("unknown", "error", Some(WaitingForEvent), false),
            ("unknown", "error", Some(Completed), false),
            ("stopped", "error", Some(Failed), true),
            ("stopped", "error", Some(Completed), false),
            ("stopped", "error", None, false),
            ("interrupted", "running", Some(Running), false),
            ("queued", "queued", None, false),
            ("stopped", "finished", Some(Completed), false),
            ("archived", "archived", None, false),
        ];
        for (runner_state, state, execution, expected) in rows {
            let task = stopped(runner_state, state, execution, false);
            let row = format!("{state}/{runner_state} ({execution:?})");
            assert_eq!(
                offered(&task, TaskActionId::Comment).is_some(),
                expected,
                "{row}"
            );
            match reason(&task, TaskActionId::Comment) {
                None => assert!(expected, "{row}"),
                Some(reason) => {
                    assert!(!expected, "{row}");
                    assert!(reason.starts_with(state_phrase(&task)), "{row}: {reason}");
                }
            }
        }
    }

    #[test]
    fn the_comment_says_whether_the_agent_keeps_its_session() {
        use ExecutionStatusDto::{Failed, Running, Unknown};
        let new_states = [
            ("interrupted", "paused", Running),
            ("interrupted", "error", Running),
            ("unknown", "error", Unknown),
            ("stopped", "error", Failed),
        ];
        for (runner_state, state, execution) in new_states {
            let row = format!("{state}/{runner_state}");
            let continues = stopped(runner_state, state, Some(execution), true);
            let effect = offered(&continues, TaskActionId::Comment)
                .and_then(|offer| offer.effect)
                .expect("offered with an effect");
            assert!(effect.contains("the same agent session"), "{row}: {effect}");

            let fresh = stopped(runner_state, state, Some(execution), false);
            let warning = offered(&fresh, TaskActionId::Comment)
                .and_then(|offer| offer.effect)
                .expect("offered with an effect");
            assert!(warning.contains("new session"), "{row}: {warning}");
        }
        // Without a runner view nobody knows: the warning, never the promise.
        let unknown = stopped("unknown", "error", None, false);
        let effect = offered(&unknown, TaskActionId::Comment)
            .and_then(|offer| offer.effect)
            .expect("offered with an effect");
        assert!(effect.contains("new session"), "{effect}");
    }

    /// A task lost while it still showed an agent's question keeps today's
    /// path: the comment answers the question.
    #[test]
    fn a_comment_on_a_lost_task_that_shows_a_question_answers_it() {
        let mut task = waiting_on("resume_agent");
        task.runner_state = RunnerState::Interrupted;
        task.state = TaskState::Error;
        assert!(offered(&task, TaskActionId::Comment).is_some());
        assert!(comment_delivery(&task, "Use v2").is_some());
    }

    /// `record` saved in the control plane as it stands.
    fn saved(service: &ProtocolService, mut record: TaskRecord) -> TaskRecord {
        service
            .control
            .store()
            .save_task(
                &mut record,
                crate::orchestration::store::TimelineWrite::Keep,
            )
            .unwrap();
        record
    }

    fn comment(key: &str, text: &str) -> SubmitCommentRequest {
        serde_json::from_value(json!({ "idempotency_key": key, "text": text }))
            .expect("a comment request")
    }

    #[test]
    fn a_comment_on_a_task_whose_workload_was_lost_waits_for_the_next_launch() {
        let root = temp_root();
        let (service, record) = service_and_record(&root, RunnerState::Interrupted);
        let record = saved(&service, reported(record, "failed", "work"));
        let owner = record.owner.clone();
        let summary = service.summarize(&record).unwrap();
        assert_eq!(summary.state, TaskState::Error);

        let sent = service
            .submit_comment(&owner, "task-1", comment("c-1", "Dokończ testy"))
            .expect("the comment is taken");
        assert!(!sent.replayed);
        let after = service.control.task(&record.task_id).unwrap();
        assert_eq!(
            after
                .resume_message
                .as_ref()
                .map(|message| message.text.as_str()),
            Some("Dokończ testy")
        );
        assert_ne!(after.runner_state, RunnerState::Interrupted, "resumed");

        let again = service
            .submit_comment(&owner, "task-1", comment("c-1", "Dokończ testy"))
            .expect("a retry is answered");
        assert!(again.replayed);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn covers_ae5_a_comment_on_a_finished_task_is_refused_with_the_reason_of_the_offer() {
        let root = temp_root();
        let (service, record) = service_and_record(&root, RunnerState::Stopped);
        let record = saved(&service, reported(record, "completed", "completed"));
        let summary = service.summarize(&record).unwrap();
        let expected = reason(&summary, TaskActionId::Comment).expect("a reason");

        let refused = service
            .submit_comment(&record.owner, "task-1", comment("c-1", "Popraw"))
            .map(|_| ());
        let (code, message) = conflict(refused);
        assert_eq!(code, "action_unavailable");
        assert_eq!(message, expected);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Only the comment goes on with a lost task: other work the owner sends
    /// waits for the owner's own resume.
    #[test]
    fn work_other_than_a_comment_does_not_resume_a_lost_task() {
        let root = temp_root();
        let (service, record) = service_and_record(&root, RunnerState::Interrupted);
        let record = saved(&service, record);

        service.resume_for_work(&record, "answer-1").unwrap();

        let after = service.control.task(&record.task_id).unwrap();
        assert_eq!(after.runner_state, RunnerState::Interrupted);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn clients_see_the_position_among_the_tasks_that_are_not_archived() {
        // The queue is the server's: another owner's task ahead in it
        // counts.
        use crate::domain::TaskId;
        use crate::orchestration::{CommandRequest, NewTask, OwnerRef, TaskEventKind};
        use narsor_protocol::controller::{MoveTaskRequest, MoveTaskTarget};
        let root = temp_root();
        let (service, first) = service_and_record(&root, RunnerState::Queued);
        let owner = first.owner.clone();
        let other_owner = OwnerRef::new("oidc:https://issuer|other");
        let id = |id: &str| TaskId::parse(id).unwrap();
        for (task_id, task_owner) in [
            ("task-2", &owner),
            ("other-1", &other_owner),
            ("task-3", &owner),
            ("task-4", &owner),
        ] {
            service
                .control
                .create_task(NewTask::new(
                    id(task_id),
                    task_owner.clone(),
                    first.launch_spec.clone(),
                ))
                .unwrap();
        }
        service
            .control
            .command(
                &id("task-2"),
                CommandRequest::new(OwnerCommand::Archive, "archive-1"),
            )
            .unwrap();

        let mut ranks: Vec<(String, u32)> = service
            .list_tasks(&owner)
            .unwrap()
            .tasks
            .iter()
            .map(|task| (task.task_id.to_string(), task.rank))
            .collect();
        ranks.sort();
        assert_eq!(
            ranks,
            [
                ("task-1".to_string(), 1),
                ("task-2".to_string(), 0),
                ("task-3".to_string(), 3),
                ("task-4".to_string(), 4)
            ]
        );
        assert_eq!(service.task(&owner, "task-2").unwrap().rank, 0);

        let moved = service
            .move_task(
                &owner,
                "task-4",
                MoveTaskRequest {
                    target: MoveTaskTarget::After("task-1".to_string()),
                    expected_generation: None,
                },
            )
            .unwrap();
        assert_eq!(moved.rank, 2);
        let moves: Vec<TaskEventKind> = service
            .control
            .events_since(&id("task-4"), 0)
            .unwrap()
            .into_iter()
            .map(|event| event.kind)
            .filter(|kind| matches!(kind, TaskEventKind::Moved { .. }))
            .collect();
        assert_eq!(
            moves,
            [TaskEventKind::Moved {
                rank: moved.rank,
                // Another owner's task keeps its place but not its name.
                order: vec![id("task-1"), id("task-4"), id("task-3")],
            }]
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// #324: a script step failed permanently while its runner still waits
    /// (runner `Running`, execution `Failed`, slot held, the slot-release
    /// deadline set), as the runner reports it with its failure handoff.
    fn failed_step_with_a_waiting_runner(
        service: &ProtocolService,
        record: TaskRecord,
    ) -> TaskRecord {
        let mut record = reported(record, "failed", "work");
        if let Some(runner) = record.runner.as_mut() {
            runner.snapshot.attention = serde_json::from_value(json!([{
                "kind": "failed_step",
                "state_id": "work",
                "since": "2026-11-20T10:00:00Z",
                "waiting_id": "failure-1"
            }]))
            .expect("attention");
        }
        record.running_since = Some(chrono::Utc::now());
        record.slot_release_due_at = Some(chrono::Utc::now() + chrono::Duration::minutes(10));
        stored(service, record)
    }

    #[test]
    fn a_failed_step_with_a_waiting_runner_offers_its_repair_and_no_reason_names_a_refused_action()
    {
        let root = temp_root();
        let (service, record) = service_and_record(&root, RunnerState::Running);
        let record = failed_step_with_a_waiting_runner(&service, record);
        let served = service.summarize(&record).unwrap();
        assert_eq!(served.state, TaskState::Error);
        assert!(served.slot_release_pending);

        let offered: Vec<TaskActionId> = served
            .actions
            .iter()
            .flatten()
            .map(|offer| offer.id)
            .collect();
        for wanted in [
            TaskActionId::Restart,
            TaskActionId::Stop,
            TaskActionId::SelectStep,
            TaskActionId::RefreshEnvironment,
            TaskActionId::ReleaseSlot,
        ] {
            assert!(
                offered.contains(&wanted),
                "{wanted:?} is not offered: {offered:?}"
            );
        }
        // Nothing runs: Stop does what a pause would.
        assert!(!offered.contains(&TaskActionId::Pause));
        // Release slot says what it does and what the owner can do after it.
        let release = offered_action(&served, TaskActionId::ReleaseSlot);
        let said = release.description.as_deref().unwrap_or_default();
        assert!(said.contains("The step failed"), "{said}");
        for next in ["Start again", "Change step", "Refresh environment"] {
            assert!(said.contains(next), "{said}");
        }
        // Start again answers this failure in the runner that waits (KTD9).
        let restart = offered_action(&served, TaskActionId::Restart);
        assert_eq!(
            restart.send.as_ref().map(|send| send.resolve(&[])),
            Some(Ok(ResolvedActionSend::Operator(
                OperatorCommand::RestartStep {
                    note: None,
                    failure_key: Some("failure-1".to_string()),
                }
            )))
        );
        // A reason never sends the owner to an action refused in the same
        // state: with a live runner, and with one that no longer answers
        // (which refuses Start again and Stop).
        let mut silent = served.clone();
        if let Some(runner) = silent.runner.as_mut() {
            runner.freshness = narsor_protocol::controller::Freshness::Stale;
        }
        let names = [
            ("pause it", TaskActionId::Pause),
            ("start it again", TaskActionId::Restart),
            ("start the step again", TaskActionId::Restart),
            ("stop the task", TaskActionId::Stop),
            ("choose a step", TaskActionId::SelectStep),
            ("change the step", TaskActionId::SelectStep),
            ("write a comment", TaskActionId::Comment),
            ("write to the agent", TaskActionId::Comment),
            ("refresh the environment", TaskActionId::RefreshEnvironment),
        ];
        for (case, task) in [("live", &served), ("silent", &silent)] {
            let refused: Vec<(TaskActionId, String)> = OFFERED
                .into_iter()
                .filter_map(|id| unavailable_reason(task, id).map(|reason| (id, reason)))
                .collect();
            if case == "silent" {
                for id in [TaskActionId::Restart, TaskActionId::Stop] {
                    assert!(refused.iter().any(|(other, _)| *other == id), "{id:?}");
                }
            }
            for (id, reason) in &refused {
                for (words, action) in names {
                    let action_refused = refused.iter().any(|(other, _)| *other == action);
                    assert!(
                        action == *id || !(reason.contains(words) && action_refused),
                        "{case}: {id:?} says \"{reason}\", but {action:?} is refused too"
                    );
                }
            }
        }
        // One rule decides the offer of Archive and its acceptance.
        let archive_offered = offered.contains(&TaskActionId::Archive);
        let archive_taken = service
            .require_owner_command_available(&record, OwnerCommand::Archive, None)
            .is_ok();
        assert_eq!(archive_offered, archive_taken);
        assert!(!archive_offered, "D80: a failed step is not a final state");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The offer of `id` in `task`; panics when it is not offered.
    fn offered_action(task: &TaskSummary, id: TaskActionId) -> TaskActionOffer {
        task.actions
            .iter()
            .flatten()
            .find(|offer| offer.id == id)
            .cloned()
            .unwrap_or_else(|| panic!("{id:?} is not offered"))
    }

    /// A service and a task in `root` whose step failed while its runner
    /// waits, as stored.
    fn failed_step_task(root: &std::path::Path) -> (ProtocolService, TaskRecord) {
        let (service, record) = service_and_record(root, RunnerState::Running);
        let record = failed_step_with_a_waiting_runner(&service, record);
        (service, record)
    }

    /// The controller's report that the runner of `task-1` reached the safe
    /// point it acknowledged, through the protocol service as a controller
    /// sends it; returns the task as stored afterwards.
    fn report_safe_point(service: &ProtocolService) -> TaskRecord {
        use crate::controller_protocol::credentials::ControllerIdentity;
        use narsor_protocol::controller::ReportRequest;
        let task_id = crate::domain::TaskId::parse("task-1").unwrap();
        let mut pausing = service.control.task(&task_id).unwrap();
        if let Some(runner) = pausing.runner.as_mut() {
            runner.safe_point_generation = Some(pausing.generation);
        }
        let pausing = stored(service, pausing);
        let lease = service
            .control
            .acquire_lease("controller-1", chrono::Duration::minutes(5))
            .unwrap();
        let report = service
            .report(
                &ControllerIdentity {
                    controller_id: "controller-1".to_string(),
                },
                ReportRequest {
                    task_id: "task-1".to_string(),
                    lease_epoch: lease.epoch,
                    desired_generation: pausing.generation,
                    observation: crate::orchestration::Observation::PausedAtSafePoint,
                    resource: None,
                    summary: Default::default(),
                    observed_at: chrono::Utc::now(),
                },
            )
            .expect("the safe point is reported");
        assert!(report.applied);
        service.control.task(&task_id).unwrap()
    }

    #[test]
    fn each_action_offered_for_a_failed_step_is_accepted_at_the_send() {
        use narsor_protocol::controller::{
            OwnerCommandRequest, RefreshEnvironmentRequest, SubmitOperatorCommandRequest,
        };
        let root = temp_root();
        let (service, record) = failed_step_task(&root);
        let served = service.summarize(&record).unwrap();
        let leaves: Vec<TaskActionOffer> = served
            .actions
            .iter()
            .flatten()
            .filter(|offer| offer.surface == TaskActionSurface::Panel)
            .flat_map(|offer| match offer.kind {
                TaskActionKind::Submenu => offer.children.clone(),
                _ => vec![offer.clone()],
            })
            .collect();
        let _ = std::fs::remove_dir_all(&root);
        assert!(leaves.len() > 5, "{leaves:?}");

        for leaf in leaves {
            let label = leaf.label.clone().unwrap_or_default();
            let root = temp_root();
            let (service, record) = failed_step_task(&root);
            let owner = record.owner.clone();
            let generation = Some(record.generation);
            let send = leaf.send.as_ref().expect("a leaf sends").resolve(&[]);
            let accepted = match send.expect("a leaf resolves") {
                ResolvedActionSend::Owner(command) => service
                    .command(
                        &owner,
                        "task-1",
                        OwnerCommandRequest {
                            command,
                            idempotency_key: "owner".to_string(),
                            expected_generation: generation,
                            force: false,
                        },
                    )
                    .map(drop),
                ResolvedActionSend::Operator(command) => service
                    .submit_operator_command(
                        &owner,
                        "task-1",
                        SubmitOperatorCommandRequest {
                            command,
                            idempotency_key: "operator".to_string(),
                            expected_generation: generation,
                        },
                    )
                    .map(drop),
                ResolvedActionSend::RefreshEnvironment => service
                    .refresh_environment(
                        &owner,
                        "task-1",
                        RefreshEnvironmentRequest {
                            expected_generation: generation,
                        },
                    )
                    .map(drop),
                // Sends nothing: the client reads the draft of a new task.
                ResolvedActionSend::Clone => Ok(()),
                ResolvedActionSend::Comment(_) => panic!("{label}: a comment is not a panel leaf"),
            };
            assert!(accepted.is_ok(), "{label}: {accepted:?}");
            let after = service.control.task(&record.task_id).unwrap();
            if leaf.id == TaskActionId::Stop {
                assert_eq!(after.runner_state, RunnerState::PauseRequested, "{label}");
                assert!(after.slot_hold_until.is_some(), "{label}: the slot is kept");
            }
            let _ = std::fs::remove_dir_all(&root);
        }
    }

    #[test]
    fn change_step_of_a_failed_step_stops_the_task_and_runs_the_chosen_step_at_the_next_start() {
        use narsor_protocol::controller::SubmitOperatorCommandRequest;
        let root = temp_root();
        let (service, record) = failed_step_task(&root);
        let owner = record.owner.clone();

        service
            .submit_operator_command(
                &owner,
                "task-1",
                SubmitOperatorCommandRequest {
                    command: OperatorCommand::SelectStep {
                        target: "check".to_string(),
                        note: None,
                    },
                    idempotency_key: "change".to_string(),
                    expected_generation: Some(record.generation),
                },
            )
            .expect("the step choice is accepted");

        // Stopping at a safe point, with the slot kept; the runner that
        // waits does not get the step.
        let pausing = service.control.task(&record.task_id).unwrap();
        assert_eq!(pausing.runner_state, RunnerState::PauseRequested);
        assert!(pausing.slot_hold_until.is_some());
        assert!(pausing.implicit_stop_pending());
        let chosen = pausing
            .operator_commands
            .iter()
            .find(|command| command.idempotency_key == "change")
            .expect("queued")
            .clone();
        assert_eq!(chosen.launch_generation, pausing.generation + 1);

        // The safe point: the task resumes, and the launch it orders is the
        // one the step waits for.
        let resumed = report_safe_point(&service);
        assert!(
            matches!(
                resumed.runner_state,
                RunnerState::Provisioning | RunnerState::Queued
            ),
            "{:?}",
            resumed.runner_state
        );
        assert_eq!(resumed.generation, chosen.launch_generation);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_refresh_sent_while_a_step_change_stops_the_task_is_refused_and_the_chosen_step_still_runs()
    {
        use narsor_protocol::controller::{
            RefreshEnvironmentRequest, SubmitOperatorCommandRequest,
        };
        let root = temp_root();
        let (service, record) = failed_step_task(&root);
        let owner = record.owner.clone();
        service
            .submit_operator_command(
                &owner,
                "task-1",
                SubmitOperatorCommandRequest {
                    command: OperatorCommand::SelectStep {
                        target: "check".to_string(),
                        note: None,
                    },
                    idempotency_key: "change".to_string(),
                    expected_generation: Some(record.generation),
                },
            )
            .expect("the step choice is accepted");
        let pausing = service.control.task(&record.task_id).unwrap();
        let offer_refusal = unavailable_reason(
            &service.summarize(&pausing).unwrap(),
            TaskActionId::RefreshEnvironment,
        )
        .expect("the offer refuses a refresh while the task pauses");

        // A client with an older offer, or the CLI, sends it anyway.
        let sent = service.refresh_environment(
            &owner,
            "task-1",
            RefreshEnvironmentRequest {
                expected_generation: Some(pausing.generation),
            },
        );
        let refusal = sent.expect_err("the send refuses what the offer refuses");
        assert!(
            refusal.to_string().contains(&offer_refusal),
            "{refusal} / {offer_refusal}"
        );

        // The chosen step keeps its launch: the safe point resumes the task.
        let resumed = report_safe_point(&service);
        assert!(
            matches!(
                resumed.runner_state,
                RunnerState::Provisioning | RunnerState::Queued
            ),
            "{:?}",
            resumed.runner_state
        );
        assert!(resumed.environment_refresh_requested.is_none());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn refresh_environment_of_a_failed_step_stops_the_task_and_the_next_start_takes_the_new_environment(
    ) {
        use narsor_protocol::controller::{OwnerCommandRequest, RefreshEnvironmentRequest};
        let root = temp_root();
        let (service, record) = failed_step_task(&root);
        let owner = record.owner.clone();

        service
            .refresh_environment(
                &owner,
                "task-1",
                RefreshEnvironmentRequest {
                    expected_generation: Some(record.generation),
                },
            )
            .expect("the refresh is accepted");
        let pausing = service.control.task(&record.task_id).unwrap();
        assert_eq!(pausing.runner_state, RunnerState::PauseRequested);
        assert!(pausing.slot_hold_until.is_some());
        assert!(pausing.environment_refresh_requested.is_some());

        // The safe point keeps the task stopped; Start again relaunches it
        // at a new generation, with the environment still to assemble.
        let stopped = report_safe_point(&service);
        assert_eq!(stopped.runner_state, RunnerState::Stopped);
        service
            .command(
                &owner,
                "task-1",
                OwnerCommandRequest {
                    command: OwnerCommand::Resume,
                    idempotency_key: "start-again".to_string(),
                    expected_generation: Some(stopped.generation),
                    force: false,
                },
            )
            .expect("the task starts again");
        let relaunched = service.control.task(&record.task_id).unwrap();
        assert_eq!(relaunched.generation, stopped.generation + 1);
        assert!(relaunched.environment_refresh_requested.is_some());
        assert!(relaunched.needs_task_image());
        let _ = std::fs::remove_dir_all(&root);
    }
}
