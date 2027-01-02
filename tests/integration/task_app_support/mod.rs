//! Hand-built tasks, listings and stream events for the state and render tests
//! of the task application (U8). Nothing here needs a server: the application
//! takes a listing with `TaskApp::load` and an event with `TaskApp::on_stream`,
//! exactly as the loop would hand them over.

#![allow(dead_code)]

use chrono::{DateTime, TimeZone, Utc};
use narsor_engine::controller_protocol::{
    ControlEventEnvelope, Freshness, QueueView, RunnerView, TaskListResponse, TaskSummary,
    TimelineResponse,
};
use narsor_engine::domain::display::WorkspaceHeader;
use narsor_engine::domain::{ConductorDecisionKind, Event, EventData, ExecutionStatus, TaskId};
use narsor_engine::engine::{ConversationState, Position, PositionStatus, Timeline};
use narsor_engine::orchestration::{
    derive_task_state, AttentionItem, AttentionKind, ExecutionCursor, QueueReason,
    ResumeExhaustion, ResumeState, RunnerState, TaskEvent, TaskEventKind, TaskState, WorkloadLoss,
};
use narsor_protocol::controller::{PanelForm, PanelFormKind, PanelOffer, PauseReason};

pub fn at() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 10, 9, 12, 0, 0).unwrap()
}

/// A task in `runner_state` (a snake_case word) at queue position `rank`,
/// revision 1, generation 1.
pub fn task(id: &str, runner_state: &str, rank: u32) -> TaskSummary {
    serde_json::from_value(serde_json::json!({
        "task_id": id,
        "runner_state": runner_state,
        "generation": 1,
        "revision": 1,
        "rank": rank,
        "created_at": at(),
        "queue_sequence": rank,
        "workflow_id": "implement-feature",
        "workflow_version": 3,
        "launch_digest": "digest",
        "environment_identity": "env",
        "archive": null,
        "observation": null,
        "runner": null,
        "controller": null,
        "inputs": [],
        "as_of": at(),
    }))
    .map(|mut task: TaskSummary| {
        task.holds_slot = held_by(&task);
        task.state = served_state(&task);
        offered(task)
    })
    .expect("a task summary")
}

/// `task` with the actions the server would offer for what it shows now:
/// the client reads them, it does not work them out. Built again by every
/// builder below that changes what the offer depends on.
///
/// The server offers archive only at a terminal state of the workflow (D80),
/// which it reads from the record, or for a task that never started (#118). A
/// summary built by hand has no workflow, so a terminal execution status
/// stands for that state here. A failed execution is not one: it failed in a
/// step, not at a terminal state.
pub fn offered(mut task: TaskSummary) -> TaskSummary {
    let mut actions = narsor_engine::controller_protocol::task_actions(&task);
    let has_execution = task
        .runner
        .as_ref()
        .is_some_and(|runner| runner.execution_cursor.execution_id.is_some());
    let at_terminal_state = task.runner.as_ref().is_some_and(|runner| {
        runner.execution_status.is_terminal() && runner.execution_status != ExecutionStatus::Failed
    });
    // `never_started` of the server, as far as a summary shows it.
    let never_started = !has_execution
        && matches!(
            task.runner_state,
            RunnerState::Queued | RunnerState::Interrupted | RunnerState::Unknown
        );
    if !never_started && !at_terminal_state {
        actions
            .retain(|offer| offer.id != narsor_engine::controller_protocol::TaskActionId::Archive);
    }
    task.actions = Some(actions);
    task
}

/// `task` with the panel forms the server would offer for what it shows now.
pub fn with_panel(mut task: TaskSummary) -> TaskSummary {
    task = offered(task);
    task.panel = narsor_engine::controller_protocol::task_panel(&task);
    task
}

/// What the control plane says of a slot: compute is held in every state
/// that has a runner (or is admitted to get one).
fn held_by(task: &TaskSummary) -> bool {
    matches!(
        task.runner_state,
        RunnerState::Provisioning
            | RunnerState::Running
            | RunnerState::PauseRequested
            | RunnerState::Interrupted
            | RunnerState::Unknown
    )
}

/// What the control plane says the owner sees, for a summary the tests build
/// by hand: its own derivation, from what the summary shows.
pub fn served_state(task: &TaskSummary) -> TaskState {
    derive_task_state(
        task.runner_state,
        task.runner.as_ref().map(|runner| runner.execution_status),
        &task.resume,
        false,
        matches!(task.pause_reason, Some(PauseReason::UsageLimit { .. })),
    )
}

/// `task` with the state and the slot of a task the control plane released
/// after the work ended: the state stays, the slot goes.
pub fn without_slot(mut task: TaskSummary) -> TaskSummary {
    task.holds_slot = false;
    offered(task)
}

pub fn queued(id: &str, rank: u32) -> TaskSummary {
    task(id, "queued", rank)
}

pub fn titled(mut task: TaskSummary, title: &str) -> TaskSummary {
    task.title = Some(title.to_string());
    offered(task)
}

/// The runner reports `status`, in the workflow state `step`.
pub fn with_runner(mut task: TaskSummary, status: ExecutionStatus, step: &str) -> TaskSummary {
    task.runner = Some(runner(status, step));
    task.state = served_state(&task);
    offered(task)
}

pub fn runner(status: ExecutionStatus, step: &str) -> RunnerView {
    serde_json::from_value(serde_json::json!({
        "incarnation": "pod-1",
        "execution_status": status,
        "execution_cursor": ExecutionCursor {
            execution_id: Some("exec-1".to_string()),
            current_state: Some(step.to_string()),
            action_execution_id: None,
            current_action_type: None,
            current_decision_by: None,
        },
        "event_cursor": 1,
        "pending_input": null,
        "safe_point": false,
        "observed_at": at(),
        "received_at": at(),
        "last_contact_at": at(),
        "freshness": "live",
    }))
    .expect("a runner view")
}

/// A live controller holds the server's lease.
pub fn with_controller(mut task: TaskSummary) -> TaskSummary {
    task.controller = Some(
        serde_json::from_value(serde_json::json!({
            "controller_id": "controller-1",
            "lease_epoch": 1,
            "lease_expires_at": at(),
            "last_heartbeat_at": at(),
            "freshness": "live",
        }))
        .expect("a controller"),
    );
    offered(task)
}

pub fn waiting(mut task: TaskSummary, kind: AttentionKind) -> TaskSummary {
    task.attention.push(AttentionItem {
        kind,
        state_id: Some("review".to_string()),
        since: at(),
        waiting_id: format!("{kind:?}-{}", task.task_id),
    });
    offered(task)
}

pub fn queue_view(reason: QueueReason) -> QueueView {
    QueueView {
        message: reason.describe(),
        reason,
        since: at(),
    }
}

pub fn waiting_for_capacity(
    mut task: TaskSummary,
    position: u32,
    running: u32,
    limit: u32,
) -> TaskSummary {
    task.queue = Some(queue_view(QueueReason::WaitingForCapacity {
        position,
        running,
        limit,
    }));
    offered(task)
}

pub fn listing(tasks: Vec<TaskSummary>, cursor: &str) -> TaskListResponse {
    TaskListResponse {
        tasks,
        cursor: cursor.to_string(),
    }
}

/// One stream item: `kind` happened to `task` as its `sequence`-th event.
pub fn event(
    cursor: &str,
    task: &str,
    sequence: u64,
    runner_state: RunnerState,
    kind: TaskEventKind,
) -> Option<Result<ControlEventEnvelope, narsor::api::ClientError>> {
    Some(Ok(ControlEventEnvelope {
        cursor: cursor.to_string(),
        event: TaskEvent {
            sequence,
            task_id: TaskId::parse(task).expect("a task id"),
            at: at(),
            runner_state,
            generation: 1,
            kind,
        },
    }))
}

pub fn ids(list: &[&str]) -> Vec<TaskId> {
    list.iter().map(|id| TaskId::parse(*id).unwrap()).collect()
}

pub fn header_workspace(name: &str, repo: &str, branch: &str) -> WorkspaceHeader {
    WorkspaceHeader {
        name: name.to_string(),
        repo: repo.to_string(),
        branch: Some(branch.to_string()),
        base_branch: Some("main".to_string()),
        ..WorkspaceHeader::default()
    }
}

pub fn with_pr(mut workspace: WorkspaceHeader, url: &str) -> WorkspaceHeader {
    workspace.pr_url = Some(url.to_string());
    workspace
}

pub fn with_header_workspaces(
    mut task: TaskSummary,
    workspaces: Vec<WorkspaceHeader>,
) -> TaskSummary {
    task.workspaces = workspaces;
    offered(task)
}

/// An attempt `"<state> #1"` of an agent action with `status`, and no
/// conversation record.
pub fn position(state: &str, status: PositionStatus) -> Position {
    Position {
        label: format!("{state} #1"),
        state_id: state.to_string(),
        visit: 1,
        action_execution_id: Some(format!("act-{state}")),
        action_type: Some("agent".to_string()),
        status,
        started_at: Some(at()),
        ended_at: None,
        error: None,
        resumed_harness_session: None,
        harness_session_interrupted: false,
        waiting_for_usage_limit: false,
        retry_pending: false,
        conversation: ConversationState::NoRecord,
        session_number: Some(1),
        attempts: Vec::new(),
        harness: None,
        model: None,
        effort: None,
        harness_session_id: None,
        usage: None,
        decision_by: None,
    }
}

pub fn of_kind(mut position: Position, action_type: &str, decision_by: Option<&str>) -> Position {
    position.action_type = Some(action_type.to_string());
    position.decision_by = decision_by.map(str::to_string);
    position
}

pub fn in_step_of_kind(
    mut task: TaskSummary,
    action_type: &str,
    decision_by: Option<&str>,
) -> TaskSummary {
    let cursor = &mut task.runner.as_mut().expect("a runner").execution_cursor;
    cursor.current_action_type = Some(action_type.to_string());
    cursor.current_decision_by = decision_by.map(str::to_string);
    offered(task)
}

/// What the runner reported as the timeline of `task`: `positions`, and the
/// step it is at.
pub fn timeline(task: &str, positions: Vec<Position>, current: Option<&str>) -> TimelineResponse {
    TimelineResponse {
        task_id: task.to_owned(),
        freshness: Freshness::Live,
        observed_at: Some(at()),
        timeline: Some(Timeline {
            default_position: positions.last().map(|position| position.label.clone()),
            positions,
            ..Timeline::default()
        }),
        execution_status: Some(narsor_protocol::api::ExecutionStatusDto::Running),
        current_state: None,
        current_position: current.map(str::to_string),
    }
}

/// `n` events of an execution, sequences `1..=n`.
pub fn execution_events(n: u64) -> Vec<Event> {
    (1..=n)
        .map(|sequence| {
            Event::new(
                "exec-1".to_string(),
                EventData::StateEntered {
                    state_id: format!("state-{sequence}"),
                },
                sequence,
            )
        })
        .collect()
}

/// An execution event `data` at `sequence`.
pub fn ev(sequence: u64, data: EventData) -> Event {
    Event::new("e".to_string(), data, sequence)
}

/// The execution entered `state`.
pub fn entered(sequence: u64, state: &str) -> Event {
    ev(
        sequence,
        EventData::StateEntered {
            state_id: state.to_string(),
        },
    )
}

/// The agent chose `label`, with its `reasoning` when it gave one.
pub fn agent_chose(sequence: u64, label: &str, reasoning: Option<&str>) -> Event {
    ev(
        sequence,
        EventData::DecisionMade {
            provider: "claude".to_string(),
            output_label: label.to_string(),
            reasoning: reasoning.map(str::to_string),
        },
    )
}

/// `provider` recorded the decision for `label`.
pub fn decided(sequence: u64, provider: &str, label: &str) -> Event {
    ev(
        sequence,
        EventData::DecisionMade {
            provider: provider.to_string(),
            output_label: label.to_string(),
            reasoning: None,
        },
    )
}

/// The operator answered a pending input, choosing `label` when it is given.
pub fn operator_answered(sequence: u64, label: Option<&str>) -> Event {
    let mut data = EventData::human_input_received(serde_json::json!({}));
    if let EventData::HumanInputReceived {
        answered_by,
        output_label,
        ..
    } = &mut data
    {
        *answered_by = Some(narsor_engine::domain::event::AnsweredBy::Operator);
        *output_label = label.map(str::to_string);
    }
    ev(sequence, data)
}

/// The conductor chose `label`.
pub fn conductor_chose(sequence: u64, label: &str) -> Event {
    ev(
        sequence,
        EventData::ConductorDecision {
            decision_id: format!("d{sequence}"),
            kind: ConductorDecisionKind::ChooseOutput,
            state_id: None,
            output_label: Some(label.to_string()),
            episode: None,
            confidence: Default::default(),
            rationale: None,
        },
    )
}

/// A person chose the transition from `from` to `to`.
pub fn human_chose(sequence: u64, from: &str, to: &str) -> Event {
    ev(
        sequence,
        EventData::HumanTransitionSelected {
            from_state: from.to_string(),
            to_state: to.to_string(),
        },
    )
}

/// The form a runner reports as the pending input of a task, from the JSON of
/// an engine `PendingHumanInput`: the task's runner holds it and the row says
/// it waits (the kind follows the form's `continuation`).
pub fn with_pending(mut task: TaskSummary, form: serde_json::Value) -> TaskSummary {
    let wire_form = form.clone();
    let form: narsor_engine::engine::PendingHumanInput =
        serde_json::from_value(form).expect("a pending input");
    let kind = match form.continuation {
        narsor_engine::engine::InputContinuation::ResolveOutput => AttentionKind::Problem,
        narsor_engine::engine::InputContinuation::ApproveOutput => AttentionKind::Approval,
        _ => AttentionKind::Question,
    };
    let id = form.episode_key().to_string();
    let runner = task
        .runner
        .get_or_insert_with(|| runner(ExecutionStatus::InputNeeded, &form.state_id));
    runner.pending_input = Some(narsor_engine::controller_protocol::PendingInputRefView {
        id: id.clone(),
        attempt_id: None,
        form: wire_form,
    });
    task.attention.push(AttentionItem {
        kind,
        state_id: Some(form.state_id.to_string()),
        since: at(),
        waiting_id: id,
    });
    task.state = served_state(&task);
    let definition = stub_definition(&wire_form_of(&task));
    let kind = match definition.continuation {
        narsor_protocol::api::InputContinuationView::EntryLimit => PanelFormKind::EntryLimit,
        narsor_protocol::api::InputContinuationView::ResolvePermission => PanelFormKind::Permission,
        narsor_protocol::api::InputContinuationView::ResumeAgent
        | narsor_protocol::api::InputContinuationView::ApproveOutput => PanelFormKind::Answer,
        _ => PanelFormKind::Action,
    };
    let offer = task.panel.get_or_insert_with(|| PanelOffer {
        forms: Vec::new(),
        default: Some(0),
    });
    offer.forms.push(PanelForm {
        kind,
        waiting_id: Some(definition.episode.clone()),
        choices: Vec::new(),
        definition: Some(definition),
    });
    offered(task)
}

/// The task waits on `kind` with the identity `waiting_id`.
pub fn waiting_on(
    mut task: TaskSummary,
    kind: AttentionKind,
    waiting_id: &str,
    state: Option<&str>,
) -> TaskSummary {
    task.attention.push(AttentionItem {
        kind,
        state_id: state.map(str::to_string),
        since: at(),
        waiting_id: waiting_id.to_string(),
    });
    offered(task)
}

/// The state `task`'s runner is in offers `exits` — `(label, target,
/// description)` — and, when `override_targets` is given, an override to any
/// of them.
pub fn with_transitions(
    mut task: TaskSummary,
    from: &str,
    exits: &[(&str, &str, Option<&str>)],
    override_targets: Option<&[&str]>,
) -> TaskSummary {
    task.manual_transitions = Some(narsor_engine::controller_protocol::TransitionOffer {
        from_state: from.to_string(),
        exits: exits
            .iter()
            .map(|(label, target, description)| {
                narsor_engine::controller_protocol::TransitionExit {
                    label: (*label).to_string(),
                    target: (*target).to_string(),
                    description: description.map(str::to_string),
                }
            })
            .collect(),
        override_allowed: override_targets.is_some(),
        override_targets: override_targets
            .unwrap_or_default()
            .iter()
            .map(|target| (*target).to_string())
            .collect(),
    });
    offered(task)
}

/// The runner of `task` reports a conductor that works.
pub fn with_conductor(mut task: TaskSummary) -> TaskSummary {
    if let Some(runner) = task.runner.as_mut() {
        runner.conductor_available = true;
        runner.conductor_unavailable_reason = None;
    }
    offered(task)
}

/// The runner of `task` reports that it has no conductor, and why.
pub fn without_conductor(mut task: TaskSummary, reason: &str) -> TaskSummary {
    if let Some(runner) = task.runner.as_mut() {
        runner.conductor_available = false;
        runner.conductor_unavailable_reason = Some(reason.to_string());
    }
    offered(task)
}

/// The runner of `task` reports that it cannot switch to the default
/// `harness`, keeps `kept`, and says why (U7, R16c).
pub fn with_harness_unavailable(
    mut task: TaskSummary,
    harness: &str,
    kept: &str,
    reason: &str,
) -> TaskSummary {
    if let Some(runner) = task.runner.as_mut() {
        runner.default_harness_unavailable =
            Some(narsor_engine::orchestration::HarnessUnavailable {
                harness: harness.to_string(),
                kept: kept.to_string(),
                reason: reason.to_string(),
            });
    }
    offered(task)
}

/// One chat entry of a conductor, as the runner would serve it.
pub fn chat_entry(
    id: &str,
    sequence: u64,
    author: &str,
    kind: &str,
    text: &str,
    payload: Option<serde_json::Value>,
) -> serde_json::Value {
    serde_json::json!({
        "id": id,
        "sequence": sequence,
        "at": at(),
        "author": author,
        "kind": kind,
        "text": text,
        "payload": payload,
    })
}

/// The view of a conductor that runs on `claude-code` and has said `chat`;
/// `extra` adds or replaces fields (`decisions`, `proposals`, …).
pub fn conductor_view(
    chat: Vec<serde_json::Value>,
    extra: serde_json::Value,
) -> narsor_protocol::controller::ConductorView {
    let mut view = serde_json::json!({
        "available": true,
        "harness": "claude-code",
        "chat": chat,
    });
    if let (Some(view), Some(extra)) = (view.as_object_mut(), extra.as_object()) {
        for (key, value) in extra {
            view.insert(key.clone(), value.clone());
        }
    }
    serde_json::from_value(view).expect("a conductor view")
}

// ---------------------------------------------------------------------------
// The new-task form, the history and the repositories (U13)
// ---------------------------------------------------------------------------

use narsor_engine::controller_protocol::WorkflowWorkspaceView;
use narsor_engine::domain::ParamType;
use narsor_engine::orchestration::ArchiveTombstone;
use narsor_protocol::controller::WorkflowInputType;
use narsor_protocol::controller::{
    CapabilitiesView, RepositoryListResponse, RepositoryView, WorkflowInputView,
    WorkflowListResponse, WorkflowSource, WorkflowView,
};

/// An input a workflow declares.
pub fn workflow_input(
    name: &str,
    kind: ParamType,
    required: bool,
    description: Option<&str>,
) -> WorkflowInputView {
    WorkflowInputView {
        name: name.to_string(),
        input_type: match kind {
            ParamType::String => WorkflowInputType::String,
            ParamType::Text => WorkflowInputType::Text,
            ParamType::Integer => WorkflowInputType::Integer,
            ParamType::Boolean => WorkflowInputType::Boolean,
        },
        required,
        description: description.map(str::to_string),
        default: None,
    }
}

/// A workflow of the catalogue that loads, at version 1.
pub fn catalogue_workflow(
    name: &str,
    description: &str,
    inputs: Vec<WorkflowInputView>,
) -> WorkflowView {
    WorkflowView {
        name: name.to_string(),
        source: WorkflowSource::BuiltIn,
        description: Some(description.to_string()),
        version: Some(1),
        state_count: 1,
        initial_state: Some("start".to_string()),
        inputs,
        workspaces: Vec::new(),
        valid: true,
        violations: Vec::new(),
        overrides: false,
        origin_label: "built-in".to_string(),
        shadow_labels: Vec::new(),
        has_builtin: Some(true),
        set: None,
    }
}

/// A workspace whose repository the owner chooses when creating a task,
/// with the branch the form suggests.
pub fn workspace(name: &str, base_branch: Option<&str>) -> WorkflowWorkspaceView {
    WorkflowWorkspaceView {
        name: name.to_string(),
        description: None,
        base_branch: base_branch.map(str::to_string),
    }
}

/// `workflow`, asking a repository for each of `workspaces`.
pub fn with_workspaces(
    mut workflow: WorkflowView,
    workspaces: Vec<WorkflowWorkspaceView>,
) -> WorkflowView {
    workflow.workspaces = workspaces;
    workflow
}

pub fn catalogue(workflows: Vec<WorkflowView>) -> WorkflowListResponse {
    WorkflowListResponse { workflows }
}

/// What a server offers: `local` says whether it is the local daemon, which
/// takes repository paths of its disk.
pub fn capabilities(local: bool) -> CapabilitiesView {
    CapabilitiesView {
        connection_name: if local { "local" } else { "staging" }.to_string(),
        local_repository_paths: local,
    }
}

pub fn repository(id: &str, remote: &str) -> RepositoryView {
    RepositoryView {
        id: id.to_string(),
        name: id.to_string(),
        provider: "github".to_string(),
        remote: remote.to_string(),
        default_branch: Some("main".to_string()),
        description: None,
    }
}

pub fn registry(repositories: Vec<RepositoryView>) -> RepositoryListResponse {
    RepositoryListResponse {
        repositories,
        unreadable: Vec::new(),
    }
}

/// An archived task, archived `hours` hours after the fixed moment of the
/// fixtures.
pub fn archived(id: &str, title: &str, hours: i64) -> TaskSummary {
    let mut task = titled(task(id, "archived", 1), title);
    let requested_at = at() + chrono::Duration::hours(hours);
    task.archive = Some(ArchiveTombstone {
        idempotency_key: format!("archive-{id}"),
        generation: 2,
        requested_at,
        completed_at: Some(requested_at),
        resources_never_created: false,
        forced: false,
    });
    offered(task)
}

/// The run the archive of `task` kept, as the control plane serves it: the
/// header row of each of `positions`, with no attempts and no conversation.
pub fn archived_timeline(task: &str, positions: Vec<Position>) -> TimelineResponse {
    let mut response = timeline(task, positions, None);
    response.timeline = response
        .timeline
        .as_ref()
        .map(narsor_engine::orchestration::archived_timeline);
    response.freshness = Freshness::Stale;
    response.execution_status = Some(narsor_protocol::api::ExecutionStatusDto::Completed);
    response
}

/// A step of an archived run: done by `harness` with `model`, at `cost` USD.
pub fn archived_step(state: &str, harness: &str, model: &str, cost: f64) -> Position {
    let mut step = position(state, PositionStatus::Succeeded);
    step.harness = Some(harness.to_string());
    step.model = Some(model.to_string());
    step.usage = Some(narsor_protocol::api::PositionUsage {
        cost_usd: Some(cost),
        ..Default::default()
    });
    step
}

// ---------------------------------------------------------------------------
// The installation's default harness (U5)
// ---------------------------------------------------------------------------

/// The daemon's default harness: `configured` from the configuration,
/// `override_harness` chosen over it, `supported` in the daemon's order.
pub fn harness_selection(
    configured: &str,
    override_harness: Option<&str>,
    supported: &[&str],
) -> narsor_engine::api::HarnessSelectionSnapshot {
    narsor_engine::api::HarnessSelectionSnapshot {
        supported: supported.iter().map(|name| (*name).to_string()).collect(),
        configured: configured.to_string(),
        override_harness: override_harness.map(str::to_string),
        effective: override_harness.unwrap_or(configured).to_string(),
        revision: 1,
    }
}

/// The harnesses a daemon of the tests supports, in its order.
pub const HARNESSES: [&str; 4] = ["claude-code", "codex", "github-copilot", "opencode"];

/// An `Interrupted` task whose loss the control plane counted as `losses`
/// in a row, lost from `from`; `planned` says an automatic resume is due.
pub fn interrupted(id: &str, from: RunnerState, losses: u32, planned: bool) -> TaskSummary {
    let mut task = task(id, "interrupted", 1);
    task.resume = ResumeState {
        consecutive_losses: losses,
        next_attempt_at: planned.then(at),
        last_loss: Some(WorkloadLoss {
            termination: None,
            runner_problem: None,
            from,
            at: at(),
            lease_epoch: 1,
            reason: None,
            cause: None,
        }),
        ..ResumeState::default()
    };
    task.state = served_state(&task);
    offered(task)
}

/// The resume policy gave up on `task` with `reason` (the server's words).
pub fn exhausted(mut task: TaskSummary, reason: &str) -> TaskSummary {
    task.resume.next_attempt_at = None;
    task.resume.exhausted = Some(ResumeExhaustion {
        reason: reason.to_string(),
        at: at(),
        announced: true,
    });
    task.state = served_state(&task);
    offered(task)
}

/// The stream's `AutoResumed` of `task` at `sequence`: attempt `attempt` of
/// five, the task back to provisioning.
pub fn auto_resumed(
    cursor: &str,
    task: &str,
    sequence: u64,
    attempt: u32,
) -> Option<Result<ControlEventEnvelope, narsor::api::ClientError>> {
    event(
        cursor,
        task,
        sequence,
        RunnerState::Provisioning,
        TaskEventKind::AutoResumed {
            attempt,
            limit: 5,
            loss_reason: None,
        },
    )
}

/// The pending form of the last wait `task` got.
fn wire_form_of(task: &TaskSummary) -> serde_json::Value {
    task.runner
        .as_ref()
        .and_then(|runner| runner.pending_input.as_ref())
        .map(|pending| pending.form.clone())
        .expect("a pending input")
}

/// The definition the server would send for the wait whose form is `form`:
/// recorded data of the test (`tests/fixtures/panel_definitions.json`, one
/// `{form, def}` pair per wait the tests use), so no test needs a server or
/// the code that builds definitions. A wait without a record has to get one.
pub fn stub_definition(form: &serde_json::Value) -> narsor_protocol::panel::PanelDefinition {
    let records: Vec<serde_json::Value> =
        serde_json::from_str(include_str!("../../fixtures/panel_definitions.json"))
            .expect("the recorded definitions");
    let record = records
        .into_iter()
        .find(|record| &record["form"] == form)
        .unwrap_or_else(|| {
            panic!(
                "no recorded definition for this wait; add `{{form, def}}` to the fixture:\n{form}"
            )
        });
    serde_json::from_value(record["def"].clone()).expect("a recorded definition")
}

pub fn usage_waiting(id: &str, rank: u32, reason: serde_json::Value) -> TaskSummary {
    let mut value = serde_json::to_value(task(id, "stopped", rank)).expect("a summary");
    value["pause_reason"] = reason;
    let mut task: TaskSummary = serde_json::from_value(value).expect("a paused summary");
    task.state = served_state(&task);
    offered(task)
}

pub fn usage_limit(harness: &str, resumes_at: DateTime<Utc>) -> serde_json::Value {
    serde_json::json!({
        "kind": "usage_limit",
        "harness": harness,
        "resumes_at": resumes_at,
    })
}

/// `app` on a computer that has the owner's folder. No instance answers.
pub fn with_owner_folder(app: narsor::tui::task_app::TaskApp) -> narsor::tui::task_app::TaskApp {
    let root = crate::catalogue_approval::TempDir::new();
    let offline = narsor::api::ApiClient::new("127.0.0.1:9".parse().unwrap(), "token");
    let computer =
        crate::catalogue_approval::Computer::new(&root.0, "a", std::sync::Arc::new(offline));
    std::fs::create_dir_all(&computer.folder).unwrap();
    app.with_catalogue(computer.client, None)
}

/// The backend's message of [`quota_refused`].
pub const QUOTA_MESSAGE: &str = "pods \"narsor-task-a\" is forbidden: exceeded quota: narsor-quota";

/// A task whose Pod a namespace quota refused (#308): a failed provisioning
/// the resume policy does not retry, its cause and the backend's message in
/// the last observation.
pub fn quota_refused(id: &str) -> TaskSummary {
    let mut task = exhausted(
        task(id, "interrupted", 1),
        &format!("could not resume automatically: {QUOTA_MESSAGE}"),
    );
    task.observation = Some(
        serde_json::from_value(serde_json::json!({
            "observation": {"kind": "workload_lost", "state_known": true},
            "summary": {
                "workload_present": false,
                "storage_present": true,
                "runner_status": null,
                "detail": QUOTA_MESSAGE,
                "cause": "quota_exceeded",
            },
            "resource": null,
            "observed_at": at(),
            "received_at": at(),
            "freshness": "live",
        }))
        .expect("an observation"),
    );
    waiting_on(
        task,
        AttentionKind::ProvisioningFailed,
        "provisioning-1",
        None,
    )
}
