//! Rescheduling of waiting tasks.

use crate::controller_protocol::service::ProtocolService;

impl ProtocolService {
    /// Re-evaluates admission against the task budget, announcing every task
    /// that changed.
    ///
    /// Runs after the mutation that prompted it was committed, so a failure
    /// here must not fail that request: it is logged, and the next trigger
    /// decides again. The daemon also calls it periodically, because some
    /// inputs change without any request: a controller's lease runs out, the
    /// operator edits the task limit.
    pub fn reschedule(&self) {
        // Read under the schedule lock: a limit changed meanwhile applies.
        match self.control.schedule_with(|| self.scheduling_policy()) {
            Ok(changed) => {
                for task_id in changed {
                    self.notify(&task_id);
                }
            }
            Err(error) => {
                tracing::warn!(%error, "scheduler: admission pass failed");
            }
        }
    }
}
