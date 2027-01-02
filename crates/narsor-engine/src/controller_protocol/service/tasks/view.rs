//! The parts of a task summary derived from its record and workflow.

use crate::automations::HookPhase;
use crate::controller_protocol::wire::*;
use crate::domain::{
    effective_title, one_line_label, ActionConfig, WorkflowDefinition, WorkspaceHeader,
    GENERATED_TITLE_MAX_CHARS,
};
use crate::engine::{manual_override_allowed, PositionStatus, Timeline};
use crate::orchestration::{
    AttentionItem, AttentionKind, GateHookStatus, InputStatus, RunnerState, TaskRecord,
};
use crate::workspace::state::launch_headers;

/// The entry and exit scripts of the watched gate the task waits at (R20),
/// from [`crate::orchestration::WatchedGate::automation`]; `None` while the
/// gate has no script. After a forced archive a pending exit script shows as
/// skipped: none is claimed any more (D115).
pub(super) fn gate_automation(record: &TaskRecord) -> Option<TaskGateAutomationView> {
    let gate = record.watched_gate.as_ref()?;
    let automation = gate.automation.as_ref()?;
    if automation.hooks.is_empty() {
        return None;
    }
    let forced = record
        .archive
        .as_ref()
        .is_some_and(|archive| archive.forced);
    let skipped_by_force = |hook: &crate::orchestration::GateHook| {
        forced && hook.hook == HookPhase::Out && hook.status == GateHookStatus::Pending
    };
    let hooks = automation
        .hooks
        .iter()
        .map(|hook| GateHookView {
            automation: hook.automation.clone(),
            hook: hook.hook.as_str().to_string(),
            status: match hook.status {
                GateHookStatus::Pending if skipped_by_force(hook) => "skipped",
                GateHookStatus::Pending => "pending",
                GateHookStatus::Succeeded => "succeeded",
                GateHookStatus::Failed => "failed",
                GateHookStatus::Skipped => "skipped",
                GateHookStatus::Unrecognized => "unrecognized",
            }
            .to_string(),
            attempts: hook.attempts(),
            max_attempts: automation.max_attempts(hook.hook),
            last_error: hook.last_error().map(str::to_owned),
            log: hook
                .log
                .iter()
                .map(|entry| GateHookAttemptView {
                    attempt: entry.attempt,
                    at: entry.at,
                    error: entry.error.clone(),
                    skipped: entry.skipped.clone(),
                    retry_at: entry.retry_at,
                })
                .collect(),
            waiting_for: hook
                .waiting_for
                .clone()
                .filter(|_| hook.status == GateHookStatus::Pending && !skipped_by_force(hook)),
        })
        .collect();
    Some(TaskGateAutomationView {
        step: gate.watch.step.clone(),
        queue: gate.watch.queue.clone(),
        episode: gate.episode.clone(),
        phase: automation.phase,
        problem: None,
        hooks,
        exit: automation.exit.as_ref().map(|exit| GateExitView {
            choice: exit.choice.clone(),
            author: exit.author.as_str().to_string(),
            waits_for_resume: ordered_exit(record).is_some_and(|exit| exit.waits_for_resume),
        }),
    })
}

/// The ordered exit of the watched gate that no runner took yet
/// ([`TaskRecord::ordered_exit`]).
pub(super) fn ordered_exit(record: &TaskRecord) -> Option<GateExitView> {
    let (choice, author) = record.ordered_exit()?;
    Some(GateExitView {
        choice,
        author: author.as_str().to_string(),
        waits_for_resume: record.runner_state == RunnerState::Stopped,
    })
}

/// What waits on the owner: the runner's last report — minus the requests
/// the owner has answered since (an answer queued, delivered or consumed)
/// — plus a provisioning that failed. Oldest first.
pub(super) fn task_attention(record: &TaskRecord) -> Vec<AttentionItem> {
    if record.runner_state.is_archival() {
        return Vec::new();
    }
    let answered = |waiting_id: &str| {
        record.inputs.iter().any(|input| {
            input.pending_input_id == waiting_id
                && matches!(
                    input.status,
                    InputStatus::Queued | InputStatus::Delivered | InputStatus::Consumed
                )
        })
    };
    // Already cleaned when the snapshot was accepted.
    let mut items: Vec<AttentionItem> = record
        .runner
        .iter()
        .flat_map(|runner| &runner.snapshot.attention)
        .filter(|item| !answered(&item.waiting_id))
        .cloned()
        .collect();
    // The backend gave up before any execution existed: the runner (if one
    // ever reported) never got as far as creating one, and no runner of the
    // current launch was ready. A runner lost after it was ready is a lost
    // runner, not a failed provisioning, whether or not it reported an
    // execution.
    if matches!(
        record.runner_state,
        RunnerState::Interrupted | RunnerState::Unknown
    ) && never_started(record)
    {
        items.push(AttentionItem {
            kind: AttentionKind::ProvisioningFailed,
            state_id: None,
            since: record
                .observed
                .as_ref()
                .map_or(record.created_at, |observed| observed.received_at),
            waiting_id: format!("provisioning-{}", record.generation),
        });
    }
    items.sort_by_key(|item| item.since);
    items
}

/// Whether a runner of the task ever reported an execution of its workflow.
/// A task without one never ran a step: it is queued, or its provisioning
/// failed.
pub(crate) fn has_execution(record: &TaskRecord) -> bool {
    record
        .runner
        .as_ref()
        .is_some_and(|runner| runner.snapshot.execution_cursor.execution_id.is_some())
}

/// Whether Start again of the task also assembles its environment again
/// (#308): its provisioning failed (`provisioning_failed`: no execution was
/// reported and no runner of the launch was ready, [`never_started`]) and
/// its workload is gone (`Interrupted`). An `Unknown` task
/// with no execution reads as a failed provisioning too, but its
/// environment is not refreshed ([`environment_refresh_refusal`]), so it
/// starts with the environment it has. The one rule for the offer's text
/// and for the command, so the two cannot disagree.
///
/// [`environment_refresh_refusal`]: crate::orchestration::environment_refresh_refusal
pub(crate) fn start_again_refreshes(runner_state: RunnerState, provisioning_failed: bool) -> bool {
    runner_state == RunnerState::Interrupted && provisioning_failed
}

/// Whether the task never started: no execution was reported, no runner of
/// its current launch was ready, and no workload is wanted or may run (it is
/// queued, or its provisioning failed). Its archive cuts no work (#118,
/// #308).
pub(crate) fn never_started(record: &TaskRecord) -> bool {
    !has_execution(record)
        && record.running_since.is_none()
        && matches!(
            record.runner_state,
            RunnerState::Queued | RunnerState::Interrupted | RunnerState::Unknown
        )
}

/// The label of the attempt under way — in progress or awaiting a decision
/// — the last one if several.
pub(super) fn current_position(timeline: &Timeline) -> Option<String> {
    timeline
        .positions
        .iter()
        .rev()
        .find(|position| {
            matches!(
                position.status,
                PositionStatus::InProgress | PositionStatus::AwaitingDecision
            )
        })
        .map(|position| position.label.clone())
}

/// The sealed workflow of the task and the state of it the runner last
/// reported; `None` while there is no such report or the workflow cannot be
/// read. Read without validation, so a task of a stored-only spec version
/// still shows where it stopped.
fn reported_state(record: &TaskRecord) -> Option<(WorkflowDefinition, &str)> {
    let current = record
        .runner
        .as_ref()?
        .snapshot
        .execution_cursor
        .current_state
        .as_deref()?;
    let definition = record.launch_spec.stored_definition().ok()?;
    Some((definition, current))
}

/// The transitions an owner can ask for out of the state the runner last
/// reported, read from the sealed workflow snapshot. A running task offers
/// its exits and, where the workflow allows it, the override. A stopped task
/// offers its declared exits only: the runner of its next start carries the
/// exit out, and a jump anywhere is the choice of a step. Any other state,
/// and a task this build does not run ([`runnable`]), offers none.
pub(crate) fn manual_transitions(record: &TaskRecord) -> Option<TransitionOffer> {
    if !runnable(record) {
        return None;
    }
    let declared_only = match record.runner_state {
        RunnerState::Running => false,
        RunnerState::Stopped => true,
        _ => return None,
    };
    let (definition, current) = reported_state(record)?;
    let mut offer = transition_offer(&definition, current)?;
    if declared_only {
        offer.override_allowed = false;
        offer.override_targets.clear();
    }
    Some(offer)
}

/// Whether the execution of the task sits in a terminal state of its sealed
/// workflow (D80): the runner reported a terminal execution status, and the
/// state it reported is marked `terminal` in the workflow. A terminal status
/// alone is not enough: a failed step ends the execution as failed while its
/// state is not a terminal one.
pub(crate) fn at_workflow_terminal_state(record: &TaskRecord) -> bool {
    let terminal_status = record
        .runner
        .as_ref()
        .is_some_and(|runner| runner.snapshot.execution_status.is_terminal());
    terminal_status
        && reported_state(record).is_some_and(|(definition, current)| {
            definition
                .states
                .get(current)
                .is_some_and(|state| state.terminal)
        })
}

/// Every step of the workflow, for the stop in which the owner may choose
/// one: the task is stopped (a finished workflow is stopped too), or its
/// step failed and its runner waits (the choice stops it first, #324). The first is the
/// initial step, the rest follow by name. `None` elsewhere, so a list of
/// tasks does not carry it, when the sealed workflow cannot be read, and for
/// a task this build does not run ([`runnable`]).
pub(crate) fn workflow_steps(record: &TaskRecord) -> Option<Vec<StepView>> {
    let may_choose = record.runner_state == RunnerState::Stopped || record.failed_step_waits();
    if !may_choose || !runnable(record) {
        return None;
    }
    let definition = record.launch_spec.stored_definition().ok()?;
    let initial = definition.initial_state.to_string();
    let mut ids: Vec<String> = definition.states.keys().map(ToString::to_string).collect();
    ids.sort();
    if let Some(at) = ids.iter().position(|id| *id == initial) {
        let first = ids.remove(at);
        ids.insert(0, first);
    }
    Some(
        ids.into_iter()
            .filter_map(|id| {
                let kind = step_kind(definition.states.get(id.as_str())?);
                Some(StepView {
                    label: id.clone(),
                    id,
                    kind,
                })
            })
            .collect(),
    )
}

/// Whether this build runs the task's launch spec version. A task of a
/// stored-only version keeps its history, but is offered no step and no
/// exit: neither could run.
fn runnable(record: &TaskRecord) -> bool {
    narsor_protocol::launch::unrunnable_launch_spec_version(u64::from(record.launch_spec.version))
        .is_none()
}

/// What kind of step `state` is, as the owner's choice of a step shows it.
pub(crate) fn step_kind(state: &crate::domain::State) -> StepKind {
    match &state.action {
        Some(ActionConfig::Agent(_)) => StepKind::Agent,
        Some(ActionConfig::Profile(_)) => StepKind::Profile,
        Some(ActionConfig::Script(_)) => StepKind::Script,
        Some(ActionConfig::Human(_)) => StepKind::Human,
        Some(ActionConfig::Decision(_)) => StepKind::Decision,
        None => StepKind::Terminal,
    }
}

/// What an owner can ask for out of `current` in `definition`.
pub(crate) fn transition_offer(
    definition: &WorkflowDefinition,
    current: &str,
) -> Option<TransitionOffer> {
    let state = definition.states.get(current)?;
    let mut exits: Vec<TransitionExit> = Vec::new();
    let mut labels: Vec<(&String, &String)> = state.transitions.iter().collect();
    labels.sort();
    for (label, target) in labels {
        if exits.iter().any(|exit| exit.target == *target) {
            continue;
        }
        exits.push(TransitionExit {
            label: label.clone(),
            target: target.clone(),
            description: state
                .choices
                .iter()
                .find(|output| output.label == *label)
                .and_then(|output| output.description.clone()),
        });
    }
    let override_allowed = manual_override_allowed(state);
    let mut override_targets: Vec<String> = if override_allowed {
        definition
            .states
            .keys()
            .filter(|id| id.as_str() != current)
            .cloned()
            .collect()
    } else {
        Vec::new()
    };
    override_targets.sort();
    Some(TransitionOffer {
        from_state: current.to_string(),
        exits,
        override_allowed,
        override_targets,
    })
}

/// The task's title: the operator's, else the conductor's, which a runner
/// reports and the server therefore reduces to one short plain line.
pub(super) fn task_title(record: &TaskRecord) -> Option<String> {
    let generated = record
        .runner
        .as_ref()
        .and_then(|runner| runner.snapshot.generated_title.as_deref())
        .and_then(|title| one_line_label(title, GENERATED_TITLE_MAX_CHARS));
    effective_title(record.launch_spec.title.as_deref(), generated.as_deref())
}

/// The workspace rows a task shows: what was frozen when it was archived,
/// else what its runner reported, else what the launch spec knows, which is
/// all there is while the task waits in the queue. The workspaces keep the
/// launch spec's order.
pub fn task_workspaces(record: &TaskRecord) -> Vec<WorkspaceHeader> {
    let frozen = record
        .archived_run
        .as_ref()
        .map(|run| run.workspaces.as_slice());
    let last_reported = record
        .runner
        .as_ref()
        .map(|runner| runner.snapshot.workspaces.as_slice());
    let reported = [frozen, last_reported]
        .into_iter()
        .flatten()
        .find(|workspaces| !workspaces.is_empty());
    match reported {
        // A remote runner's word is not trusted with a terminal.
        Some(workspaces) => workspaces
            .iter()
            .cloned()
            .map(WorkspaceHeader::sanitized)
            .collect(),
        None => launch_headers(&record.launch_spec.workspace),
    }
}
