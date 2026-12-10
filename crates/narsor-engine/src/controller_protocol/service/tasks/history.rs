//! A task's timeline and the owner's event stream.

use super::view::current_position;
use crate::controller_protocol::error::ProtocolResult;
use crate::controller_protocol::service::ProtocolService;
use crate::controller_protocol::wire::*;
use crate::domain::{TaskId, TerminalStatus};
use crate::engine::Timeline;
use crate::orchestration::{
    archived_timeline, OrchestrationStore, OwnerRef, TaskEvent, TaskOutcome, TaskRecord,
};

/// The timeline a task serves: the last one its runner reported, read from
/// its files, or for an archived task the copy frozen at archive in the
/// record, else (a task archived before that copy was kept, in a record not
/// yet converted) its last reported one trimmed the same way.
pub(crate) fn served_timeline(
    record: &TaskRecord,
    store: &OrchestrationStore,
) -> ProtocolResult<Option<Timeline>> {
    if record.runner_state.is_archival() {
        return Ok(frozen_timeline(record));
    }
    Ok(store.reported_timeline(record)?)
}

/// [`served_timeline`] without the event links and the ids of each step:
/// what the step headers alone hold. Reads no history file.
pub(crate) fn served_steps(
    record: &TaskRecord,
    store: &OrchestrationStore,
) -> ProtocolResult<Option<Timeline>> {
    if record.runner_state.is_archival() {
        return Ok(frozen_timeline(record));
    }
    Ok(store.reported_steps(record)?)
}

/// What an archival task shows of its run; see [`served_timeline`].
fn frozen_timeline(record: &TaskRecord) -> Option<Timeline> {
    match &record.archived_run {
        Some(run) => run.timeline.clone(),
        None => record
            .runner
            .as_ref()
            .and_then(|runner| runner.snapshot.timeline.as_ref())
            .map(archived_timeline),
    }
}

/// What the run of an archived task used and when it ended, from the timeline
/// it shows ([`frozen_timeline`]), which is in the record: no file is read.
/// `None` for a task that is not archived.
pub(crate) fn archived_run_totals(record: &TaskRecord) -> Option<ArchivedRunTotals> {
    if !record.runner_state.is_archival() {
        return None;
    }
    let timeline = frozen_timeline(record);
    Some(ArchivedRunTotals {
        usage: timeline.as_ref().and_then(narsor_protocol::api::sum),
        ended_at: timeline.as_ref().and_then(|timeline| {
            timeline
                .positions
                .iter()
                .filter_map(|position| position.ended_at)
                .max()
        }),
        outcome: record.outcome.as_ref().map(outcome_view),
    })
}

/// The wire form of a recorded outcome.
fn outcome_view(outcome: &TaskOutcome) -> TaskOutcomeView {
    let (kind, state, status) = match outcome {
        TaskOutcome::Terminal { state, status } => (
            TaskOutcomeKind::Terminal,
            Some(state.clone()),
            Some(match status {
                TerminalStatus::Completed => TerminalStatusView::Completed,
                TerminalStatus::Failed => TerminalStatusView::Failed,
                TerminalStatus::Cancelled => TerminalStatusView::Cancelled,
            }),
        ),
        TaskOutcome::Stopped { state } => (TaskOutcomeKind::Stopped, state.clone(), None),
        TaskOutcome::Error { state } => (TaskOutcomeKind::Error, state.clone(), None),
        TaskOutcome::Unfinished { state } => (TaskOutcomeKind::Unfinished, state.clone(), None),
    };
    TaskOutcomeView {
        kind,
        state,
        status,
    }
}

impl ProtocolService {
    /// The task's timeline ([`served_timeline`]).
    pub fn timeline(&self, owner: &OwnerRef, task_id: &str) -> ProtocolResult<TimelineResponse> {
        let record = self.owned_task(owner, task_id)?;
        let now = self.control.now();
        let runner = record.runner.as_ref();
        let timeline = served_timeline(&record, self.control.store())?;
        Ok(TimelineResponse {
            freshness: match runner {
                Some(runner) => self.runner_freshness(&record, runner, now)?,
                None => Freshness::Stale,
            },
            observed_at: runner.map(|runner| runner.snapshot.observed_at),
            execution_status: runner.map(|runner| runner.snapshot.execution_status),
            current_state: runner
                .and_then(|runner| runner.snapshot.execution_cursor.current_state.clone()),
            current_position: timeline.as_ref().and_then(current_position),
            timeline,
            task_id: record.task_id.to_string(),
        })
    }

    /// The task's events after `after`.
    pub fn events(
        &self,
        owner: &OwnerRef,
        task_id: &str,
        after: u64,
    ) -> ProtocolResult<Vec<TaskEvent>> {
        let record = self.owned_task(owner, task_id)?;
        Ok(self.control.events_since(&record.task_id, after)?)
    }

    /// Every event the owner has not seen yet according to `cursor`, merged
    /// across tasks in commit-time order (each task's own order kept), with
    /// `cursor` advanced past them. `only` restricts it to one task.
    pub fn catch_up(
        &self,
        owner: &OwnerRef,
        only: Option<&TaskId>,
        cursor: &mut StreamCursor,
    ) -> ProtocolResult<Vec<ControlEventEnvelope>> {
        let task_ids = match only {
            Some(task_id) => vec![task_id.clone()],
            None => {
                // The active tasks first, the archive index second: a task
                // that moves between the two is seen at least once. An
                // archived task is opened only when it has an event the
                // cursor has not seen.
                let store = self.control.store();
                let mut task_ids = store.list_task_ids()?;
                let listed: std::collections::HashSet<TaskId> = task_ids.iter().cloned().collect();
                task_ids.extend(
                    store
                        .archive_index()?
                        .into_iter()
                        .filter(|row| {
                            row.owner == *owner
                                && !listed.contains(&row.task_id)
                                && cursor.position(&row.task_id) < row.revision
                        })
                        .map(|row| row.task_id),
                );
                task_ids
            }
        };
        let mut per_task = Vec::new();
        for task_id in task_ids {
            let record = match self.control.task(&task_id) {
                Ok(record) => record,
                Err(crate::orchestration::OrchestrationError::TaskNotFound(_)) => continue,
                Err(error) => return Err(error.into()),
            };
            if record.owner != *owner {
                continue;
            }
            let events = self
                .control
                .events_since(&task_id, cursor.position(&task_id))?;
            if !events.is_empty() {
                per_task.push(std::collections::VecDeque::from(events));
            }
        }

        let mut merged = Vec::new();
        while let Some(next) = per_task
            .iter()
            .enumerate()
            .filter_map(|(index, events)| events.front().map(|event| (index, event.at)))
            .min_by_key(|(_, at)| *at)
            .map(|(index, _)| index)
        {
            let event = per_task[next]
                .pop_front()
                .expect("chosen queue is not empty");
            cursor.advance(&event.task_id, event.sequence);
            merged.push(ControlEventEnvelope {
                cursor: cursor.to_string(),
                event,
            });
        }
        Ok(merged)
    }
}
