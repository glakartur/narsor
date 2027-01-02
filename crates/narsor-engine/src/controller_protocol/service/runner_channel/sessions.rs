//! Runner credentials and sessions.

use crate::controller_protocol::credentials::{ControllerIdentity, RunnerIdentity, RunnerRole};
use crate::controller_protocol::error::{ProtocolError, ProtocolResult};
use crate::controller_protocol::service::ProtocolService;
use crate::controller_protocol::wire::*;
use crate::domain::TaskLaunchSpec;
use crate::orchestration::{RunnerState, TaskRecord};
use narsor_protocol::controller::EgressReporterGrant;

impl ProtocolService {
    /// Issues the credential of a new runner incarnation, replacing the
    /// task's previous one (KTD3).
    ///
    /// Only the current lease holder may, only for the task's
    /// current generation, and only while a runner may be launched
    /// (Provisioning or Running).
    pub fn issue_runner_credential(
        &self,
        identity: &ControllerIdentity,
        task_id: &str,
        request: RunnerCredentialRequest,
    ) -> ProtocolResult<RunnerCredentialResponse> {
        self.issue_session(identity, task_id, request, RunnerRole::Worker, |record| {
            if matches!(
                record.runner_state,
                RunnerState::Provisioning | RunnerState::Running
            ) {
                return Ok(());
            }
            Err(ProtocolError::conflict(
                "runner_launch_not_allowed",
                format!(
                    "task '{}' cannot launch a runner while {:?}",
                    record.task_id, record.runner_state
                ),
            ))
        })
    }

    /// Issues a session credential of `role` to the lease holder for the
    /// task's current generation, once `gate` accepts the task's record.
    pub(crate) fn issue_session(
        &self,
        identity: &ControllerIdentity,
        task_id: &str,
        request: RunnerCredentialRequest,
        role: RunnerRole,
        gate: impl FnOnce(&TaskRecord) -> ProtocolResult<()>,
    ) -> ProtocolResult<RunnerCredentialResponse> {
        let record = self.controller_task(identity, task_id)?;
        let lease = self.require_lease_at(identity, request.lease_epoch)?;
        if request.generation != record.generation {
            return Err(ProtocolError::conflict(
                "stale_generation",
                format!(
                    "task '{}' is at generation {}, not {}",
                    record.task_id, record.generation, request.generation
                ),
            ));
        }
        gate(&record)?;
        let incarnation = self.checked_incarnation(&request.incarnation)?;
        let reporter = self.filter_on_for_new_pod();
        let issued = self.credentials.issue_session_with_reporter(
            role,
            &record.task_id,
            incarnation,
            record.generation,
            lease.epoch,
            self.config.runner_credential_ttl,
            reporter,
        )?;
        Ok(RunnerCredentialResponse {
            task_id: issued.session.task_id,
            generation: issued.session.launch_generation,
            incarnation: issued.session.incarnation,
            credential: issued.credential.expose().to_string(),
            expires_at: issued.session.expires_at,
            egress: issued.reporter.map(|reporter| EgressReporterGrant {
                reporter_credential: reporter.expose().to_string(),
            }),
        })
    }

    /// Whether the Pod that a credential is issued for gets the egress
    /// filter, and so a filter credential. The settings decide per Pod at
    /// its launch. When they cannot be read, the Pod gets the filter: a
    /// filter with the last allowlist the controller wrote blocks too much,
    /// a missing one blocks nothing.
    fn filter_on_for_new_pod(&self) -> bool {
        self.task_egress_effective_enabled()
            .unwrap_or_else(|error| {
                tracing::warn!(
                    %error,
                    "task egress: cannot read whether the filter is on; the new Pod gets it"
                );
                true
            })
    }

    /// The incarnation a controller names for a credential, trimmed, or a
    /// `400` when it is not one.
    fn checked_incarnation<'a>(&self, incarnation: &'a str) -> ProtocolResult<&'a str> {
        let incarnation = incarnation.trim();
        if incarnation.is_empty() || incarnation.len() > MAX_INCARNATION_LEN {
            return Err(ProtocolError::bad_request(
                "invalid_incarnation",
                "an incarnation is a non-empty identifier of at most 256 characters",
            ));
        }
        Ok(incarnation)
    }

    /// Refuses a call that writes the task's work state when the caller is
    /// a read-only runner (D63): its credential reads and nothing else.
    pub(crate) fn require_worker(identity: &RunnerIdentity) -> ProtocolResult<()> {
        match identity.role {
            RunnerRole::Worker => Ok(()),
            RunnerRole::Reader => Err(ProtocolError::Forbidden),
        }
    }

    /// The task's sealed launch spec, to its working runner on its first
    /// start (R5, KTD3). Only a worker credential of a launch no start or
    /// resume superseded gets it — the gate already refuses an older
    /// incarnation's — and a reader never does: it reads the storage copy.
    /// The runner checks the content digest itself; the spec is never
    /// logged.
    pub fn runner_launch_spec(&self, identity: &RunnerIdentity) -> ProtocolResult<TaskLaunchSpec> {
        Self::require_worker(identity)?;
        let record = self.control.task(&identity.task_id)?;
        if record.supersedes_launch(identity.launch_generation) {
            return Err(ProtocolError::Unauthorized);
        }
        // A controller starts a runner only after it reported the
        // environment; a spec without one is not what the runner was
        // started for.
        if record.launch_spec.pinned_environment().is_none() {
            return Err(ProtocolError::conflict(
                "environment_not_assembled",
                format!(
                    "the environment of task '{}' is not assembled yet",
                    record.task_id
                ),
            ));
        }
        Ok(record.launch_spec)
    }

    /// Extends the runner's credential.
    pub fn runner_renew(&self, identity: &RunnerIdentity) -> ProtocolResult<RunnerRenewResponse> {
        let session = self
            .credentials
            .touch_runner(identity, Some(self.config.runner_credential_ttl))?
            .ok_or(ProtocolError::Unauthorized)?;
        Ok(RunnerRenewResponse {
            expires_at: session.expires_at,
        })
    }
}

/// Longest incarnation identifier accepted (a Pod UID is 36 characters).
const MAX_INCARNATION_LEN: usize = 256;

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use chrono::Duration;
    use narsor_protocol::controller::{RunnerCredentialRequest, SetTaskEgressRequest};
    use serde_json::json;

    use crate::controller_protocol::credentials::ControllerIdentity;
    use crate::controller_protocol::service::test_launches::NoLaunches;
    use crate::controller_protocol::service::ProtocolService;
    use crate::domain::{
        ResolvedEnvironment, ResourceProfile, TaskId, TaskLaunchSpec, TaskWorkspace,
    };
    use crate::orchestration::{
        ControlPlane, ControllerReport, NewTask, Observation, ObservedSummary, OwnerRef,
        SchedulingPolicy,
    };
    use crate::persistence::ServerStatePaths;

    struct TempRoot(std::path::PathBuf);

    impl Drop for TempRoot {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// Whether the runner credential that a lease holder gets for a
    /// provisioning task carries a filter credential, with the owner's
    /// choice `enabled` and the administrator's `required`.
    fn carries_filter_credential(enabled: bool, required: bool) -> bool {
        let root = TempRoot(
            std::env::temp_dir().join(format!("narsor-sessions-{}", uuid::Uuid::new_v4())),
        );
        let service = ProtocolService::new(
            ControlPlane::new(ServerStatePaths::new(root.0.join("state"))),
            Arc::new(NoLaunches::over(root.0.join("catalog"))),
        );
        // The owner's choice first: a required filter cannot be turned off.
        if !enabled {
            service
                .set_task_egress(SetTaskEgressRequest {
                    enabled: false,
                    own_entries: Vec::new(),
                    revision: 0,
                })
                .unwrap();
        }
        let service = service.with_task_egress_required(required);
        let (_, code) = service
            .credentials
            .create_enrollment(None, Duration::minutes(10))
            .unwrap();
        let signed = crate::auth::pop::signed_enrollment_request(
            code.expose(),
            &crate::auth::pop::ControllerKey::generate(),
        );
        let controller = service
            .credentials
            .redeem_enrollment(&signed.enrollment_code, &signed.public_key, &signed.proof)
            .unwrap()
            .unwrap();
        let control = service.control_plane();
        let lease = control
            .acquire_lease(&controller.controller_id, Duration::days(1))
            .unwrap();
        let task_id = TaskId::parse("task-1").unwrap();
        let spec = TaskLaunchSpec::new(
            "steps",
            1,
            json!({}),
            TaskWorkspace::default(),
            ResolvedEnvironment::harness_only("claude-code"),
            ResourceProfile::new(1000, 2048),
        );
        control
            .create_task(NewTask::new(task_id.clone(), OwnerRef::new("owner"), spec))
            .unwrap();
        control
            .schedule(&SchedulingPolicy {
                max_concurrent_tasks: Some(1),
                ..SchedulingPolicy::default()
            })
            .unwrap();
        let generation = control.task(&task_id).unwrap().generation;
        control
            .report(ControllerReport {
                task_id: task_id.clone(),
                lease: lease.token(),
                desired_generation: generation,
                observation: Observation::StartAccepted,
                resource: None,
                summary: ObservedSummary {
                    termination: None,
                    workload_present: true,
                    storage_present: true,
                    runner_status: None,
                    detail: None,
                    cause: None,
                    remaining: Vec::new(),
                },
                observed_at: control.now(),
            })
            .unwrap();

        let response = service
            .issue_runner_credential(
                &ControllerIdentity {
                    controller_id: controller.controller_id,
                },
                task_id.as_str(),
                RunnerCredentialRequest {
                    lease_epoch: lease.epoch,
                    generation,
                    incarnation: "pod-1".into(),
                },
            )
            .unwrap();
        response.egress.is_some_and(|egress| {
            egress
                .reporter_credential
                .starts_with(&format!("nsf.{task_id}."))
        })
    }

    #[test]
    fn the_credential_response_carries_a_filter_credential_only_when_the_filter_is_on() {
        for (enabled, required, expected) in [
            (true, false, true),
            (false, false, false),
            (false, true, true),
        ] {
            assert_eq!(
                carries_filter_credential(enabled, required),
                expected,
                "enabled: {enabled}, required: {required}"
            );
        }
    }
}
