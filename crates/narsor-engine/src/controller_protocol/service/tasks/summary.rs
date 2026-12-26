//! The normalized summary of a task.

use chrono::{DateTime, Utc};

use super::view::{
    gate_automation, manual_transitions, ordered_exit, task_attention, task_title, task_workspaces,
    workflow_steps,
};
use crate::controller_protocol::credentials::CredentialStore;
use crate::controller_protocol::error::{ProtocolError, ProtocolResult};
use crate::controller_protocol::service::ProtocolService;
use crate::controller_protocol::wire::*;
use crate::orchestration::{ControlPlane, RunnerObservation, RunnerState, TaskRecord};

impl ProtocolService {
    /// The normalized summary of a record.
    pub fn summarize(&self, record: &TaskRecord) -> ProtocolResult<TaskSummary> {
        let now = self.control.now();
        let controller = self.controller_presence(now)?;
        let rank = self.control.queue_position(record)?;
        self.summarize_with(record, now, controller, rank)
    }

    /// [`Self::summarize`] with the server's controller already looked up,
    /// as of `now`, and the record's 1-based position in the queue (0 for an
    /// archived task).
    pub(super) fn summarize_with(
        &self,
        record: &TaskRecord,
        now: DateTime<Utc>,
        controller: Option<ControllerPresence>,
        rank: u32,
    ) -> ProtocolResult<TaskSummary> {
        let mut summary = stored_summary(record, &self.credentials)?;
        set_presence(&mut summary, now, controller);
        summary.rank = rank;
        if let (Some(view), Some(runner)) = (summary.runner.as_mut(), &record.runner) {
            view.freshness = self.runner_freshness(record, runner, now)?;
        }
        summary.queue_entry = self
            .task_queue_entry(record)
            .map(|entry| TaskQueueEntryView {
                queue: entry.queue,
                step: entry.step,
                episode: entry.episode,
                since: entry.created_at,
            });
        if let Some(gate) = &mut summary.gate_automation {
            let catalogue = self.catalogue();
            let automations = self
                .automation_catalog(&catalogue)
                .queues
                .remove(&gate.queue)
                .map(|queue| queue.automations)
                .unwrap_or_default();
            gate.problem = self.automation_worker_problem(&catalogue, &automations);
        }
        // Last: the offer reads the rest of the summary.
        let mut actions = super::actions::offer(&summary);
        // One comment waits on a pause at a time: another is refused until a
        // runner takes it (`comment_pending`), so the offer does not promise it.
        if record.resume_message.is_some() {
            actions.retain(|offer| offer.id != TaskActionId::Comment);
        }
        // Archive only at a terminal state of the workflow (D80), which only
        // the record knows.
        if super::actions::archive_reason(record).is_some() {
            actions.retain(|offer| offer.id != TaskActionId::Archive);
        }
        summary.actions = Some(actions);
        // After the actions: the panel reads the same summary and the offer.
        summary.panel = super::panel::offer_forms(&summary);
        Ok(summary)
    }

    /// The `summary` of an archived task from its header, with the values of
    /// the moment: what [`Self::summarize_with`] makes of its record. The
    /// rest of them stay empty for an archived task: it has no rank, no queue
    /// entry and no live runner.
    pub(super) fn complete_archived(
        &self,
        mut summary: TaskSummary,
        now: DateTime<Utc>,
        controller: Option<ControllerPresence>,
    ) -> TaskSummary {
        set_presence(&mut summary, now, controller);
        // In the order of `summarize_with`: each reads what is set before it.
        summary.actions = Some(super::actions::offer(&summary));
        summary.panel = super::panel::offer_forms(&summary);
        summary
    }

    /// Live only while the task expects a runner, the runner's launch is
    /// current, and it was heard from within the staleness window.
    pub(crate) fn runner_freshness(
        &self,
        record: &TaskRecord,
        runner: &RunnerObservation,
        now: DateTime<Utc>,
    ) -> ProtocolResult<Freshness> {
        let expects_runner = matches!(
            record.runner_state,
            RunnerState::Provisioning | RunnerState::Running | RunnerState::PauseRequested
        );
        if !expects_runner || record.supersedes_launch(runner.launch_generation) {
            return Ok(Freshness::Stale);
        }
        let last_contact = self
            .credentials
            .runner_session(&record.task_id)?
            .filter(|session| session.incarnation == runner.incarnation)
            .and_then(|session| session.last_contact_at);
        let heard = last_contact.map_or(runner.received_at, |contact| {
            contact.max(runner.received_at)
        });
        Ok(if now - heard <= self.config.runner_stale_after {
            Freshness::Live
        } else {
            Freshness::Stale
        })
    }
}

/// Sets the time of the read and the server's controller, and with it the
/// freshness of what that controller observed.
fn set_presence(
    summary: &mut TaskSummary,
    now: DateTime<Utc>,
    controller: Option<ControllerPresence>,
) {
    summary.as_of = now;
    if let Some(observation) = summary.observation.as_mut() {
        observation.freshness = controller
            .as_ref()
            .map_or(Freshness::Stale, |presence| presence.freshness);
    }
    summary.controller = controller;
}

/// The summary of an archived task as its header keeps it: everything but
/// the values of the moment, which are empty ([`stored_summary`]).
pub(crate) fn archived_summary(
    control: &ControlPlane,
    record: &TaskRecord,
) -> ProtocolResult<TaskSummary> {
    stored_summary(record, &CredentialStore::new(control.clone()))
}

/// The part of a summary that comes from the task's own files. The values
/// of the moment are empty: no controller, queue entry, actions or panel,
/// rank 0, every freshness `Stale`, and `as_of` the time of the last event.
fn stored_summary(
    record: &TaskRecord,
    credentials: &CredentialStore,
) -> ProtocolResult<TaskSummary> {
    let session = credentials.runner_session(&record.task_id)?;
    let runner = match &record.runner {
        Some(runner) => {
            let last_contact_at = session
                .as_ref()
                .filter(|session| session.incarnation == runner.incarnation)
                .and_then(|session| session.last_contact_at);
            Some(RunnerView {
                incarnation: runner.incarnation.clone(),
                execution_status: runner.snapshot.execution_status,
                execution_cursor: runner.snapshot.execution_cursor.clone(),
                event_cursor: runner.snapshot.event_cursor,
                pending_input: runner
                    .snapshot
                    .pending_input
                    .as_ref()
                    .map(pending_input_view)
                    .transpose()?,
                safe_point: runner.snapshot.safe_point,
                problem: runner.snapshot.problem.clone(),
                conductor_available: runner.snapshot.conductor_available,
                conductor_unavailable_reason: runner.snapshot.conductor_unavailable_reason.clone(),
                agent_session_resumable: runner.snapshot.agent_session_resumable,
                default_harness_unavailable: runner.snapshot.default_harness_unavailable.clone(),
                observed_at: runner.snapshot.observed_at,
                received_at: runner.received_at,
                last_contact_at,
                freshness: Freshness::Stale,
            })
        }
        None => None,
    };
    Ok(TaskSummary {
        task_id: record.task_id.clone(),
        runner_state: record.runner_state,
        state: record.task_state(),
        holds_slot: record.holds_capacity(),
        generation: record.generation,
        revision: record.revision,
        rank: 0,
        created_at: record.created_at,
        state_since: record.state_since,
        queue_sequence: record.queue_sequence,
        workflow_id: record.launch_spec.workflow_id.clone(),
        workflow_version: record.launch_spec.workflow_version,
        launch_digest: record.launch_spec.digest.clone(),
        environment_identity: record.launch_spec.environment_identity().map(str::to_owned),
        task_image: record
            .launch_spec
            .pinned_environment()
            .and_then(|environment| environment.base_image.as_ref())
            .map(|image| image.pinned.clone()),
        task_image_access: record
            .launch_spec
            .pinned_environment()
            .filter(|environment| environment.base_image.is_some())
            .map(|environment| environment.task_image_access()),
        archive: record.archive.clone(),
        observation: record.observed.as_ref().map(|observed| ObservationView {
            observation: observed.observation,
            summary: observed.summary.clone(),
            resource: observed.resource.clone(),
            observed_at: observed.observed_at,
            received_at: observed.received_at,
            freshness: Freshness::Stale,
        }),
        runner,
        controller: None,
        inputs: record.inputs.iter().map(InputView::from).collect(),
        operator_commands: record
            .operator_commands
            .iter()
            .map(OperatorCommandView::from)
            .collect(),
        attention: task_attention(record),
        queue: record.queue.as_ref().map(QueueView::from),
        workspaces: task_workspaces(record),
        ticket: record.launch_spec.ticket.clone(),
        title: task_title(record),
        manual_transitions: manual_transitions(record),
        slot_release_pending: record.slot_release_pending(),
        steps: workflow_steps(record),
        actions: None,
        panel: None,
        resume: record.resume.clone(),
        pause_reason: pause_reason(record),
        owner_stop: record.owner_stop,
        queue_entry: None,
        gate_automation: gate_automation(record),
        ordered_exit: ordered_exit(record),
        archived_run: super::history::archived_run_totals(record),
        as_of: record.last_event.at,
    })
}

/// Why the task is paused, when the control plane paused it: a wait for the
/// harness's usage limit, while it makes the task `Paused`. The planned
/// resume is the reset time plus the margin, or the next try when the
/// harness gave no reset time.
fn pause_reason(record: &TaskRecord) -> Option<PauseReason> {
    let wait = record.usage_wait.as_ref()?;
    (record.task_state() == TaskState::Paused).then(|| PauseReason::UsageLimit {
        harness: wait.harness.clone(),
        resumes_at: wait.resume_at,
    })
}

fn pending_input_view(
    pending: &crate::orchestration::PendingInputRef,
) -> ProtocolResult<PendingInputRefView> {
    let form = serde_json::to_value(&pending.form)
        .map_err(|error| ProtocolError::Internal(error.to_string()))?;
    Ok(PendingInputRefView {
        id: pending.id.clone(),
        attempt_id: pending.attempt_id.clone(),
        form,
    })
}
