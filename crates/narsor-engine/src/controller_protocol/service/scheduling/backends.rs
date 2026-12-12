//! Rescheduling of waiting tasks, and what is left of the default backend.

use crate::controller_protocol::error::{ProtocolError, ProtocolResult};
use crate::controller_protocol::service::ProtocolService;
use crate::controller_protocol::wire::*;

impl ProtocolService {
    /// The answer of the default-backend route, which goes with the protocol
    /// change (plan `2026-12-12-1522-refactor-one-server-one-backend`, U3):
    /// the server has one backend, so it is the configured, the effective
    /// and the only one, and nobody chose it.
    pub fn default_backend(&self) -> ProtocolResult<DefaultBackendView> {
        let backend = self.wire_backend_id().to_string();
        Ok(DefaultBackendView {
            configured: backend.clone(),
            override_backend: None,
            effective: backend,
            revision: 0,
            updated_at: None,
        })
    }

    /// Refuses to choose a default backend: the server has one backend.
    /// The route goes with the protocol change (U3).
    pub fn set_default_backend(
        &self,
        _request: SetDefaultBackendRequest,
    ) -> ProtocolResult<DefaultBackendView> {
        Err(ProtocolError::bad_request(
            "backend_selection_removed",
            "the server has one backend: a default backend can no longer be chosen",
        ))
    }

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
