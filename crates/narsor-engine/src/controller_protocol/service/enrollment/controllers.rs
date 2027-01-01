//! Enrolled controllers: listing, revocation, key rotation and presence.

use chrono::{DateTime, Utc};

use crate::controller_protocol::credentials::{ControllerIdentity, ControllerRecord};
use crate::controller_protocol::error::{ProtocolError, ProtocolResult};
use crate::controller_protocol::service::automation_worker::stored_worker_report;
use crate::controller_protocol::service::lease::lease_view;
use crate::controller_protocol::service::ProtocolService;
use crate::controller_protocol::wire::*;

impl ProtocolService {
    /// Every controller identity.
    pub fn controllers(&self) -> ProtocolResult<ControllerListResponse> {
        let controllers = self
            .credentials
            .controllers()?
            .iter()
            .map(|record| self.controller_view(record))
            .collect::<ProtocolResult<_>>()?;
        Ok(ControllerListResponse { controllers })
    }

    /// Revokes a controller identity and fences its lease (R37).
    pub fn revoke_controller(&self, controller_id: &str) -> ProtocolResult<ControllerView> {
        let record = {
            let mut gate = self.lock_worker_gate();
            let owns_worker = !matches!(
                self.credentials.observer_worker_session_controllers(),
                Ok(controllers) if !controllers.iter().any(|owner| owner == controller_id)
            );
            let record = self
                .credentials
                .revoke_controller(controller_id)?
                .ok_or(ProtocolError::NotFound)?;
            if owns_worker {
                // Nobody removes its worker now: the scripts end by themselves.
                gate.left_at = Some(self.control.now());
                self.lose_runs_of_ended_worker();
            }
            record
        };
        // Its lease expired with it: new starts are withheld until another
        // controller holds the lease, and the waiting tasks say so.
        self.reschedule();
        self.controller_view(&record)
    }

    /// Replaces the calling controller's key with the request's new one,
    /// which must sign the rotation itself (proof of possession).
    pub fn rotate_controller_key(
        &self,
        identity: &ControllerIdentity,
        request: RotateKeyRequest,
    ) -> ProtocolResult<RotateKeyResponse> {
        let message =
            crate::auth::pop::rotation_message(&identity.controller_id, &request.public_key);
        if !crate::auth::pop::verify(&request.public_key, &message, &request.proof) {
            return Err(ProtocolError::bad_request(
                "invalid_key_proof",
                "the new key must sign the rotation of this identity",
            ));
        }
        let record = self
            .credentials
            .rotate_controller_key(&identity.controller_id, &request.public_key)?
            .ok_or(ProtocolError::Unauthorized)?;
        Ok(RotateKeyResponse {
            controller_id: record.controller_id,
            rotated_at: record.key_rotated_at.unwrap_or_else(|| self.control.now()),
        })
    }

    /// Records a heartbeat and answers with the server's view.
    ///
    /// What it reports is kept with the controller. A change of it re-runs
    /// admission: tasks may now wait for, or no longer wait for, a published
    /// task image or the controller's Docker. The answer names the
    /// automation workers this controller must keep running, and the
    /// revision of the effective task egress allowlist.
    pub fn heartbeat(
        &self,
        identity: &ControllerIdentity,
        request: HeartbeatRequest,
    ) -> ProtocolResult<HeartbeatResponse> {
        let changed = self
            .credentials
            .record_heartbeat_reporting(
                &identity.controller_id,
                HeartbeatRequest {
                    automation_worker: request.automation_worker.map(stored_worker_report),
                    set_automation_workers: request
                        .set_automation_workers
                        .into_iter()
                        .map(|(prefix, report)| (prefix, stored_worker_report(report)))
                        .collect(),
                    ..request
                },
            )?
            .ok_or(ProtocolError::Unauthorized)?;
        if changed {
            self.reschedule();
        }
        let lease = self.control.held_lease(&identity.controller_id)?;
        let workers = self.wanted_automation_workers(&identity.controller_id);
        Ok(HeartbeatResponse {
            controller_id: identity.controller_id.clone(),
            server_time: self.control.now(),
            lease: lease.map(lease_view),
            automation_worker: workers.owner,
            set_automation_workers: workers.sets,
            catalogue: self
                .catalogue()
                .version()
                .map(|version| version.id().clone()),
            task_egress: self.task_egress_revision(),
        })
    }

    /// The revision of the effective task egress allowlist for a heartbeat
    /// answer. A store that cannot be read now does not fail the heartbeat:
    /// the answer names none, and the controller keeps what it wrote.
    fn task_egress_revision(&self) -> Option<String> {
        match self.task_egress_allowlist() {
            Ok(allowlist) => Some(allowlist.revision),
            Err(error) => {
                tracing::warn!(%error, "the task egress allowlist cannot be read for a heartbeat");
                None
            }
        }
    }

    pub(crate) fn controller_presence(
        &self,
        now: DateTime<Utc>,
    ) -> ProtocolResult<Option<ControllerPresence>> {
        let Some(lease) = self.control.lease()? else {
            return Ok(None);
        };
        let record = self.credentials.controller(&lease.controller_id)?;
        let last_heartbeat_at = record.as_ref().and_then(|record| record.last_heartbeat_at);
        let live = now < lease.expires_at
            && record
                .as_ref()
                .is_some_and(|record| record.revoked_at.is_none())
            && last_heartbeat_at
                .is_some_and(|heartbeat| now - heartbeat <= self.config.controller_stale_after);
        Ok(Some(ControllerPresence {
            controller_id: lease.controller_id,
            lease_epoch: lease.epoch,
            lease_expires_at: lease.expires_at,
            last_heartbeat_at,
            freshness: if live {
                Freshness::Live
            } else {
                Freshness::Stale
            },
        }))
    }

    fn controller_view(&self, record: &ControllerRecord) -> ProtocolResult<ControllerView> {
        let holds_lease = self.control.held_lease(&record.controller_id)?.is_some();
        Ok(ControllerView {
            controller_id: record.controller_id.clone(),
            name: record.name.clone(),
            enrolled_at: record.enrolled_at,
            revoked_at: record.revoked_at,
            last_heartbeat_at: record.last_heartbeat_at,
            holds_lease: holds_lease && record.revoked_at.is_none(),
        })
    }
}
