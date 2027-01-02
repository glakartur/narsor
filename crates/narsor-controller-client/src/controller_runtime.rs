//! Production adapters from the engine's HTTP identity to generic controller runtime.

use std::path::Path;

use narsor_controller_runtime::{
    load_or_enroll_with, ControllerLink, EnrollmentClient, EnrollmentError,
};
use narsor_protocol::controller::{
    AckResponse, ActiveRuntime, ActiveRuntimeQuery, ClaimSecretRequestsResponse, CommandAck,
    CommandsResponse, ControllerTaskEgress, EnvironmentReport, EnvironmentReportResponse,
    HeartbeatRequest, HeartbeatResponse, LeaseView, ObserverWorkerCredentialRequest,
    ObserverWorkerCredentialResponse, ReportRequest, ReportResponse, RunnerCredentialRequest,
    RunnerCredentialResponse, SecretOutcome,
};
use narsor_shared::api_error::ClientError;

use crate::client::{ClientOptions, ControllerClient};
use crate::pop::ControllerCredential;

impl ControllerLink for ControllerClient {
    async fn acquire_lease(&self, ttl: Option<u64>) -> Result<LeaseView, ClientError> {
        ControllerClient::acquire_lease(self, ttl).await
    }
    async fn renew_lease(&self, epoch: u64, ttl: Option<u64>) -> Result<LeaseView, ClientError> {
        ControllerClient::renew_lease(self, epoch, ttl).await
    }
    async fn release_lease(&self, epoch: u64) -> Result<LeaseView, ClientError> {
        ControllerClient::release_lease(self, epoch).await
    }
    async fn heartbeat(&self, report: &HeartbeatRequest) -> Result<HeartbeatResponse, ClientError> {
        ControllerClient::heartbeat_reporting(self, report).await
    }
    async fn active_runtime(
        &self,
        query: &ActiveRuntimeQuery,
    ) -> Result<ActiveRuntime, ClientError> {
        ControllerClient::active_runtime(self, query).await
    }
    async fn task_egress(&self) -> Result<ControllerTaskEgress, ClientError> {
        ControllerClient::task_egress(self).await
    }
    async fn claim_secret_requests(&self) -> Result<ClaimSecretRequestsResponse, ClientError> {
        ControllerClient::claim_secret_requests(self).await
    }
    async fn send_secret_result(
        &self,
        id: &str,
        outcome: &SecretOutcome,
    ) -> Result<(), ClientError> {
        ControllerClient::send_secret_result(self, id, outcome).await
    }
    async fn component_file(&self, sha256: &str) -> Result<Vec<u8>, ClientError> {
        ControllerClient::component_file(self, sha256)
            .await
            .map(Into::into)
    }
    async fn commands(
        &self,
        wait: u64,
        since: Option<u64>,
    ) -> Result<CommandsResponse, ClientError> {
        ControllerClient::commands(self, wait, since).await
    }
    async fn acknowledge(&self, acks: Vec<CommandAck>) -> Result<AckResponse, ClientError> {
        ControllerClient::acknowledge(self, acks).await
    }
    async fn report(&self, report: &ReportRequest) -> Result<ReportResponse, ClientError> {
        ControllerClient::report(self, report).await
    }
    async fn issue_runner_credential(
        &self,
        task: &str,
        request: &RunnerCredentialRequest,
    ) -> Result<RunnerCredentialResponse, ClientError> {
        ControllerClient::issue_runner_credential(self, task, request).await
    }
    async fn issue_reader_credential(
        &self,
        task: &str,
        request: &RunnerCredentialRequest,
    ) -> Result<RunnerCredentialResponse, ClientError> {
        ControllerClient::issue_reader_credential(self, task, request).await
    }
    async fn fetch_launch_spec(
        &self,
        task: &str,
        generation: u64,
    ) -> Result<serde_json::Value, ClientError> {
        ControllerClient::fetch_launch_spec(self, task, generation).await
    }
    async fn report_environment(
        &self,
        task: &str,
        report: &EnvironmentReport,
    ) -> Result<EnvironmentReportResponse, ClientError> {
        ControllerClient::report_environment(self, task, report).await
    }
    async fn issue_observer_worker_credential(
        &self,
        request: &ObserverWorkerCredentialRequest,
    ) -> Result<ObserverWorkerCredentialResponse, ClientError> {
        ControllerClient::issue_observer_worker_credential(self, request).await
    }
    async fn revoke_observer_worker_credential(
        &self,
        request: &ObserverWorkerCredentialRequest,
    ) -> Result<(), ClientError> {
        ControllerClient::revoke_observer_worker_credential(self, request).await
    }
}

struct ProtocolEnrollment<'o> {
    options: &'o ClientOptions,
}

impl EnrollmentClient for ProtocolEnrollment<'_> {
    type Client = ControllerClient;
    fn is_valid_credential(&self, credential: &str) -> bool {
        ControllerCredential::parse(credential).is_some()
    }
    fn client(&self, url: &str, credential: &str) -> Self::Client {
        ControllerClient::new(url, credential).with_options(self.options)
    }
    fn enroll<'a>(
        &'a self,
        url: &'a str,
        code: &'a str,
    ) -> narsor_controller_runtime::EnrollmentFuture<'a, Self::Client> {
        Box::pin(async move {
            let (client, enrolled) = ControllerClient::enroll_with_options(url, code, self.options)
                .await
                .map_err(|e| e.to_string())?;
            let credential = client
                .credential()
                .ok_or_else(|| "enrollment returned no credential".to_string())?;
            tracing::info!(controller_id = %enrolled.controller_id, "controller: enrolled");
            Ok((client, credential))
        })
    }
}

/// Loads the controller credential or enrolls and saves one before first use.
pub async fn load_or_enroll(
    url: &str,
    path: &Path,
    code: Option<&str>,
) -> Result<ControllerClient, EnrollmentError> {
    load_or_enroll_with_options(url, path, code, &ClientOptions::default()).await
}

/// [`load_or_enroll`], the client behaving as `options` say — enrollment
/// included (KTD8).
pub async fn load_or_enroll_with_options(
    url: &str,
    path: &Path,
    code: Option<&str>,
    options: &ClientOptions,
) -> Result<ControllerClient, EnrollmentError> {
    load_or_enroll_with(&ProtocolEnrollment { options }, url, path, code).await
}
