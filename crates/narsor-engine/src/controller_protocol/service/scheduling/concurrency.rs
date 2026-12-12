//! Admission of waiting tasks and the limit of tasks processed at once.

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

    /// Changes the limit of tasks processed at once. Waiting tasks start at
    /// once under a higher limit; a lower one stops new starts, takes back
    /// reservations over it, and asks running tasks to stop at a safe point.
    pub fn set_max_concurrent_tasks(&self, limit: Option<u32>) {
        *self.lock_max_concurrent_tasks() = limit;
        self.reschedule();
        self.limit_stop_pass();
    }

    pub(crate) fn lock_max_concurrent_tasks(&self) -> std::sync::MutexGuard<'_, Option<u32>> {
        self.max_concurrent_tasks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}
