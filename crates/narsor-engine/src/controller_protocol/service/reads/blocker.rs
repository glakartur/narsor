//! Whether a read of a task's content can go to its live runner.

use std::sync::Arc;

use chrono::{DateTime, Utc};

use crate::controller_protocol::error::ProtocolResult;
use crate::controller_protocol::service::ProtocolService;
use crate::controller_protocol::wire::*;
use crate::orchestration::{ConversationAvailability, OwnerRef, RunnerState, TaskRecord};

impl ProtocolService {
    /// The owner's task for a read of its content, on the blocking pool.
    /// `check` validates the request; it runs after the ownership check, so
    /// that a task of another owner stays `NotFound`, and before the read
    /// counts as one.
    pub(super) async fn owned_task_for_read(
        self: &Arc<Self>,
        owner: &OwnerRef,
        task_id: &str,
        check: impl FnOnce() -> ProtocolResult<()> + Send + 'static,
    ) -> ProtocolResult<TaskRecord> {
        let (owner, task_id) = (owner.clone(), task_id.to_string());
        self.run_blocking(move |service| {
            let record = service.owned_task(&owner, &task_id)?;
            check()?;
            service.note_details_read(&record);
            Ok(record)
        })
        .await
    }

    /// [`Self::live_read_blocker`] as of now, on the blocking pool.
    pub(super) async fn live_read_blocker_now(
        self: &Arc<Self>,
        record: &TaskRecord,
    ) -> ProtocolResult<Option<ReadBlocker>> {
        let record = record.clone();
        self.run_blocking(move |service| service.live_read_blocker(&record, service.control.now()))
            .await
    }

    /// Why the task's own runner cannot be asked for content right now (a
    /// conversation page, execution events), or `None` when it is live.
    ///
    /// A stopped or interrupted task has none, and its content is read by a
    /// read-only runner ([`ReadBlocker::Reader`], D63) — never by the control
    /// plane reading storage, and never by starting the task's own runner.
    /// `Unknown` is not read that way: its previous runner may still be
    /// alive and hold the storage.
    pub(super) fn live_read_blocker(
        &self,
        record: &TaskRecord,
        now: DateTime<Utc>,
    ) -> ProtocolResult<Option<ReadBlocker>> {
        use ConversationUnavailableReason as Reason;
        let runner = record.runner.as_ref();
        Ok(match record.runner_state {
            RunnerState::Archiving | RunnerState::Archived => {
                Some(ReadBlocker::Unavailable(Reason::Archived))
            }
            RunnerState::Stopped => Some(ReadBlocker::Reader(Reason::Paused)),
            RunnerState::Interrupted => Some(ReadBlocker::Reader(Reason::Interrupted)),
            RunnerState::Unknown => Some(ReadBlocker::Unavailable(Reason::Interrupted)),
            RunnerState::Queued
            | RunnerState::Provisioning
            | RunnerState::Running
            | RunnerState::PauseRequested => match runner {
                None => Some(ReadBlocker::Unavailable(Reason::NotStarted)),
                Some(runner) if self.runner_freshness(record, runner, now)? == Freshness::Stale => {
                    Some(ReadBlocker::Unavailable(Reason::RunnerUnreachable))
                }
                Some(runner) => match &runner.snapshot.conversation {
                    ConversationAvailability::Live { .. } => None,
                    ConversationAvailability::Unavailable { .. } => {
                        Some(ReadBlocker::Unavailable(Reason::RunnerReported))
                    }
                },
            },
        })
    }
}

/// Why a read of a task's content cannot go to its live runner.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ReadBlocker {
    /// Nobody can serve the read now; the reason says why.
    Unavailable(ConversationUnavailableReason),
    /// The task has no runner of its own and is one a read-only runner may
    /// read (`Stopped`, `Interrupted`, D63). The reason is what to say if the
    /// task stops being one meanwhile.
    Reader(ConversationUnavailableReason),
}
