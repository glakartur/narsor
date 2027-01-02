//! Controller reports of what became of its runners.

use crate::controller_protocol::credentials::ControllerIdentity;
use crate::controller_protocol::error::ProtocolResult;
use crate::controller_protocol::service::lease::lease_token;
use crate::controller_protocol::service::ProtocolService;
use crate::controller_protocol::wire::*;
use crate::orchestration::{ControllerReport, Observation, RunnerState, TaskRecord};

impl ProtocolService {
    /// Accepts a controller's observation, fenced by its lease epoch.
    ///
    /// `PausedAtSafePoint` additionally requires the runner to have
    /// acknowledged a safe point for the current generation (KTD2): compute
    /// is removed only after that, never on the controller's word alone.
    /// [`ControlPlane::report`](crate::orchestration::ControlPlane::report) enforces it, so every writer is held to it.
    pub fn report(
        &self,
        identity: &ControllerIdentity,
        request: ReportRequest,
    ) -> ProtocolResult<ReportResponse> {
        let record = self.controller_task(identity, &request.task_id)?;
        if request.observation == Observation::StartAccepted
            && record.runner_state == RunnerState::Queued
            && record.reservation.is_none()
        {
            // A start may only be accepted with a reservation; give the
            // scheduler its chance first rather than refuse a controller
            // that merely reported before any pass ran.
            self.reschedule();
        }
        let outcome = self.control.report(ControllerReport {
            task_id: record.task_id.clone(),
            lease: lease_token(identity, request.lease_epoch),
            desired_generation: request.desired_generation,
            observation: request.observation,
            resource: request.resource,
            summary: request.summary,
            observed_at: request.observed_at,
        })?;
        if outcome.applied {
            self.notify(&record.task_id);
            self.reschedule();
            if record.pause_requested_by_policy() || record.implicit_stop_pending() {
                self.resume_for_stranded_work(&outcome.task, request.observation);
            }
        }
        Ok(ReportResponse {
            applied: outcome.applied,
            runner_state: outcome.task.runner_state,
            generation: outcome.task.generation,
        })
    }

    /// An answer accepted while the slot-release policy's pause was pending
    /// (the owner asked for no pause; an owner's own pause or stop stands),
    /// or the step chosen for a failed step while the stop before it was
    /// pending (#324), is stored on a task that now is `Stopped`: nothing
    /// else would resume it, so it is resumed here as `submit_input` would
    /// have, under a key of the work's own (a retry resumes once). A failure
    /// is logged only: the report is applied, and a retry of the work
    /// repairs the resume.
    pub(crate) fn resume_for_stranded_work(&self, task: &TaskRecord, observation: Observation) {
        if observation != Observation::PausedAtSafePoint
            || task.runner_state != RunnerState::Stopped
            || task.owner_stop
        {
            return;
        }
        let Some(work_key) = task.pending_work_key() else {
            return;
        };
        if let Err(error) = self.resume_for_work(task, work_key) {
            tracing::warn!(task = %task.task_id, %error, "resume for work stored during a pause failed");
        }
    }
}
