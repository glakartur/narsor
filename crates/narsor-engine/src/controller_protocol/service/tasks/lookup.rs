//! Finding an owner's tasks.

use std::collections::HashSet;

use chrono::{DateTime, Utc};

use crate::controller_protocol::error::{ProtocolError, ProtocolResult};
use crate::controller_protocol::service::ProtocolService;
use crate::controller_protocol::wire::*;
use crate::domain::TaskId;
use crate::orchestration::store::{archived_at, ArchivedEntry};
use crate::orchestration::{OwnerRef, TaskRecord};

impl ProtocolService {
    /// The owner's tasks and the stream cursor at exactly that state.
    pub fn list_tasks(&self, owner: &OwnerRef) -> ProtocolResult<TaskListResponse> {
        self.list_tasks_where(owner, None)
    }

    /// The owner's tasks, narrowed by `archived` (see [`TaskListQuery`]).
    ///
    /// The cursor is the stream's position over the owner's active tasks,
    /// whatever the filter: a client that opens the stream with it misses
    /// nothing of those still active then, and a task that archives while the
    /// stream is open simply arrives as an event.
    /// Archived tasks come newest archive first (the Historia); the others
    /// keep the control plane's own order.
    pub fn list_tasks_where(
        &self,
        owner: &OwnerRef,
        archived: Option<bool>,
    ) -> ProtocolResult<TaskListResponse> {
        let mut cursor = StreamCursor::default();
        let mut records = Vec::new();
        let mut unheaded = Vec::new();
        let mut headers = Vec::new();
        // The active tasks first, the archive second: a task that moves into
        // the archive between the two is seen at least once.
        let all = self.control.list_tasks()?;
        // Positions count every owner's tasks: the queue is the server's.
        let positions = crate::orchestration::scheduler::queue_positions(&all);
        let listed: HashSet<TaskId> = all.iter().map(|record| record.task_id.clone()).collect();
        for record in all {
            if record.owner != *owner {
                continue;
            }
            cursor.advance(&record.task_id, record.revision);
            if archived.is_none_or(|wanted| wanted == record.runner_state.is_archival()) {
                records.push(record);
            }
        }
        if archived != Some(false) {
            for entry in self.control.store().archived_entries(&listed)? {
                match entry {
                    ArchivedEntry::Header(header) if header.owner == *owner => {
                        headers.push(header);
                    }
                    ArchivedEntry::Record(record) if record.owner == *owner => {
                        unheaded.push(record);
                    }
                    _ => {}
                }
            }
        }
        let now = self.control.now();
        let controller = self.controller_presence(now)?;
        let mut tasks = Vec::with_capacity(records.len() + unheaded.len() + headers.len());
        for record in &records {
            let rank = positions.get(&record.task_id).copied().unwrap_or(0);
            let key = SortKey {
                position_key: record.position_key,
                archived_at: archived_at(record),
            };
            let summary = self.summarize_with(record, now, controller.clone(), rank)?;
            tasks.push((key, summary));
        }
        for record in unheaded {
            let key = SortKey {
                position_key: record.position_key,
                archived_at: archived_at(&record),
            };
            // One damaged file of an archived task does not cost the list.
            match self.summarize_with(&record, now, controller.clone(), 0) {
                Ok(summary) => tasks.push((key, summary)),
                Err(error) => tracing::warn!(
                    task_id = %record.task_id,
                    %error,
                    "an archived task without a readable summary is left out of the list"
                ),
            }
        }
        for header in headers {
            let key = SortKey {
                position_key: header.position_key,
                archived_at: header.archived_at,
            };
            let summary = self.complete_archived(header.summary, now, controller.clone());
            tasks.push((key, summary));
        }
        if archived == Some(true) {
            tasks.sort_by(|(a, a_task), (b, b_task)| {
                b.archived_at
                    .cmp(&a.archived_at)
                    .then_with(|| b_task.task_id.cmp(&a_task.task_id))
            });
        } else {
            // As `queue_order` sorts records.
            tasks.sort_by_key(|(key, task)| (key.position_key, task.queue_sequence));
        }
        Ok(TaskListResponse {
            tasks: tasks.into_iter().map(|(_, task)| task).collect(),
            cursor: cursor.to_string(),
        })
    }

    /// One of the owner's tasks.
    pub fn task(&self, owner: &OwnerRef, task_id: &str) -> ProtocolResult<TaskSummary> {
        let record = self.owned_task(owner, task_id)?;
        self.summarize(&record)
    }

    /// The owner's task, re-read and summarized.
    pub(super) fn owned_summary(
        &self,
        owner: &OwnerRef,
        task_id: &TaskId,
    ) -> ProtocolResult<TaskSummary> {
        let record = self.owned_task(owner, task_id.as_str())?;
        self.summarize(&record)
    }

    /// Whether `task_id` names a task of an owner other than `owner`.
    pub(super) fn someone_else_owns(
        &self,
        owner: &OwnerRef,
        task_id: &TaskId,
    ) -> ProtocolResult<bool> {
        match self.control.task(task_id) {
            Ok(record) => Ok(record.owner != *owner),
            Err(crate::orchestration::OrchestrationError::TaskNotFound(_)) => Ok(false),
            Err(error) => Err(error.into()),
        }
    }

    /// Whether `task_id` names one of the owner's tasks.
    pub fn owns(&self, owner: &OwnerRef, task_id: &TaskId) -> bool {
        self.control
            .task(task_id)
            .is_ok_and(|record| record.owner == *owner)
    }

    /// The owner's task, or `NotFound` — for an unknown id, a malformed one
    /// and another owner's alike.
    pub(crate) fn owned_task(&self, owner: &OwnerRef, task_id: &str) -> ProtocolResult<TaskRecord> {
        let task_id = TaskId::parse(task_id).map_err(|_| ProtocolError::NotFound)?;
        let record = self.control.task(&task_id)?;
        if record.owner != *owner {
            return Err(ProtocolError::NotFound);
        }
        Ok(record)
    }
}

/// What the list sorts a task by and its summary does not hold.
struct SortKey {
    position_key: u64,
    archived_at: DateTime<Utc>,
}
