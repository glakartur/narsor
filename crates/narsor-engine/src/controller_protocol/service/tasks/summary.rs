//! The normalized summary of a task.

use chrono::{DateTime, Utc};

use super::view::{
    gate_automation, manual_transitions, task_attention, task_title, task_workspaces,
    workflow_steps,
};
use crate::controller_protocol::error::{ProtocolError, ProtocolResult};
use crate::controller_protocol::service::ProtocolService;
use crate::controller_protocol::wire::*;
use crate::orchestration::{RunnerObservation, RunnerState, TaskRecord};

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
        let controller_freshness = controller
            .as_ref()
            .map_or(Freshness::Stale, |presence| presence.freshness);
        let session = self.credentials.runner_session(&record.task_id)?;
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
                    conductor_unavailable_reason: runner
                        .snapshot
                        .conductor_unavailable_reason
                        .clone(),
                    agent_session_resumable: runner.snapshot.agent_session_resumable,
                    default_harness_unavailable: runner
                        .snapshot
                        .default_harness_unavailable
                        .clone(),
                    observed_at: runner.snapshot.observed_at,
                    received_at: runner.received_at,
                    last_contact_at,
                    freshness: self.runner_freshness(record, runner, now)?,
                })
            }
            None => None,
        };
        let mut summary = TaskSummary {
            task_id: record.task_id.clone(),
            runner_state: record.runner_state,
            state: record.task_state(),
            holds_slot: record.holds_capacity(),
            generation: record.generation,
            revision: record.revision,
            rank,
            created_at: record.created_at,
            state_since: record.state_since,
            queue_sequence: record.queue_sequence,
            workflow_id: record.launch_spec.workflow_id.clone(),
            workflow_version: record.launch_spec.workflow_version,
            launch_digest: record.launch_spec.digest.clone(),
            // Empty while a controller spec's environment is not assembled.
            environment_identity: record
                .launch_spec
                .pinned_environment()
                .map(|environment| environment.identity.clone())
                .unwrap_or_default(),
            archive: record.archive.clone(),
            observation: record.observed.as_ref().map(|observed| ObservationView {
                observation: observed.observation,
                summary: observed.summary.clone(),
                resource: observed.resource.clone(),
                observed_at: observed.observed_at,
                received_at: observed.received_at,
                freshness: controller_freshness,
            }),
            runner,
            controller,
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
            queue_entry: self
                .task_queue_entry(record)
                .map(|entry| TaskQueueEntryView {
                    queue: entry.queue,
                    step: entry.step,
                    episode: entry.episode,
                    since: entry.created_at,
                }),
            gate_automation: gate_automation(record),
            environment_drift: None,
            archived_run: super::history::archived_run_totals(record),
            as_of: now,
        };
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

    /// How the record's stored environment stands against the current
    /// catalogue (R10, R11). It resolves the environment from the catalogue,
    /// so only the single-task fetch asks for it, never a list.
    pub(super) fn environment_drift(&self, record: &TaskRecord) -> EnvironmentDrift {
        if record.has_ended() {
            return EnvironmentDrift::NotApplicable;
        }
        match self.launch.resolve_environment(&record.launch_spec) {
            Ok(environment)
                if record
                    .launch_spec
                    .pinned_environment()
                    .is_some_and(|pinned| pinned.identity == environment.identity) =>
            {
                EnvironmentDrift::Current
            }
            Ok(environment) => EnvironmentDrift::Differs {
                catalogue_identity: environment.identity,
            },
            Err(error) => EnvironmentDrift::CatalogueProblem {
                code: error.code().to_string(),
                reason: error.to_string(),
            },
        }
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
