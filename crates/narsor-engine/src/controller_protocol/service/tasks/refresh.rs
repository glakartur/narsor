//! Refreshing the environment of an owner's task.

use crate::controller_protocol::error::ProtocolResult;
use crate::controller_protocol::service::ProtocolService;
use crate::controller_protocol::wire::*;
use crate::orchestration::OwnerRef;

impl ProtocolService {
    /// Asks for the environment of a stopped task to be assembled again
    /// (R14). The server reads no catalogue: the controller assembles the
    /// environment at the task's next start, and the task's events then say
    /// whether it changed. The event names `owner`, never a field of the
    /// request (R9).
    ///
    /// The control plane's guard runs once here, so a task that cannot be
    /// refreshed is refused at once, and again under the task lock.
    pub fn refresh_environment(
        &self,
        owner: &OwnerRef,
        task_id: &str,
        request: RefreshEnvironmentRequest,
    ) -> ProtocolResult<RefreshEnvironmentResponse> {
        let record = self.owned_task(owner, task_id)?;
        record.check_environment_refresh(request.expected_generation)?;
        let task = self.control.request_environment_refresh(
            &record.task_id,
            owner.clone(),
            request.expected_generation,
        )?;
        let outcome = EnvironmentRefreshResult::Requested {
            generation: task.generation,
        };
        self.notify(&task.task_id);
        // A pending start or resume of the old generation is stale now; the
        // queue decides again at the new one.
        self.reschedule();
        let task = self.owned_summary(owner, &task.task_id)?;
        Ok(RefreshEnvironmentResponse { outcome, task })
    }
}
