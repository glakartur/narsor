//! Typed clients of the controller and runner protocol.
//!
//! Both talk to a control plane by URL, not by socket address: a controller
//! or a runner lives in another environment and reaches the control plane
//! outbound (R5). Failures map onto the same [`ClientError`] the owner
//! client uses, so a refused report reads `Refused { code: "stale_lease", … }`
//! exactly like a refused owner command.

use std::time::Duration;

use reqwest::header::{HeaderValue, AUTHORIZATION, CONTENT_TYPE};
use reqwest::Method;
use serde::de::DeserializeOwned;
use serde::Serialize;

use super::pop::{rotation_message, ControllerCredential, ControllerKey};
use super::wire::*;
use narsor_protocol::api::{MaterialUploadResponse, MaterialView, BUNDLE_CONTENT_TYPE};
use narsor_protocol::controller::{
    ActiveRuntime, ActiveRuntimeQuery, ClaimSecretRequestsResponse, ControllerTaskEgress,
    SecretOutcome,
};
use narsor_shared::api_error::{handle_json_response, ClientError};

/// Bound of a plain request; a long-poll adds its own wait on top.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);

/// Bound of one material blob download or publication (U9).
const MATERIAL_TRANSFER_TIMEOUT: Duration = Duration::from_secs(300);

/// The code of the request error a state upload gets when the state is
/// larger than the control plane takes.
pub const STATE_TOO_LARGE: &str = "state_too_large";

/// The code of the request error a snapshot gets when it is larger than the
/// control plane takes ([`narsor_protocol::controller::MAX_SNAPSHOT_BODY`]).
pub const SNAPSHOT_TOO_LARGE: &str = "snapshot_too_large";

/// How a controller's client behaves beyond its URL and credential.
#[derive(Debug, Clone, Default)]
pub struct ClientOptions {
    /// Bound of `release_lease`, when it must be shorter than a plain
    /// request's: a controller stopping under a supervisor's deadline gives
    /// up on a dead control plane in time (KTD8).
    pub release_lease_timeout: Option<Duration>,
    /// Never follow a redirect: a control plane answers where it was asked,
    /// and a redirect to another host would carry signed requests there
    /// (R16).
    pub refuse_redirects: bool,
}

impl ClientOptions {
    fn http(&self) -> reqwest::Client {
        if !self.refuse_redirects {
            return reqwest::Client::new();
        }
        reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap_or_else(|_| reqwest::Client::new())
    }
}

/// How a client proves who it is.
#[derive(Clone)]
enum Credential {
    /// A runner's bearer secret (or, for a credential that is not a valid
    /// controller credential, the text as given — refused by the server).
    Bearer(String),
    /// A controller's key: every request is signed. Boxed: it is much
    /// larger than the other variants.
    Signed(Box<ControllerCredential>),
    /// Nothing (enrollment).
    None,
}

/// A small HTTP helper shared by both clients.
#[derive(Clone)]
struct Transport {
    base_url: String,
    credential: Credential,
    http: reqwest::Client,
}

impl std::fmt::Debug for Transport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The credential is a secret: never in a log line.
        f.debug_struct("Transport")
            .field("base_url", &self.base_url)
            .field("credential", &"<redacted>")
            .finish()
    }
}

impl Transport {
    fn new(base_url: impl Into<String>, credential: Credential) -> Self {
        Self::with_http(base_url, credential, reqwest::Client::new())
    }

    fn with_http(
        base_url: impl Into<String>,
        credential: Credential,
        http: reqwest::Client,
    ) -> Self {
        Self {
            base_url: base_url.into().trim_end_matches('/').to_string(),
            credential,
            http,
        }
    }

    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.base_url)
    }

    async fn get<Q: Serialize, T: DeserializeOwned>(
        &self,
        path: &str,
        query: &Q,
        wait: Duration,
    ) -> Result<T, ClientError> {
        let request = self
            .http
            .get(self.url(path))
            .query(query)
            .timeout(REQUEST_TIMEOUT + wait);
        self.send(request, Vec::new()).await
    }

    async fn post<B: Serialize, T: DeserializeOwned>(
        &self,
        path: &str,
        body: &B,
    ) -> Result<T, ClientError> {
        self.post_within(path, body, REQUEST_TIMEOUT).await
    }

    /// [`Self::post`] bounded by `timeout`.
    async fn post_within<B: Serialize, T: DeserializeOwned>(
        &self,
        path: &str,
        body: &B,
        timeout: Duration,
    ) -> Result<T, ClientError> {
        let (request, body) = self.json_post(path, body, timeout)?;
        self.send(request, body).await
    }

    /// `PUT path` carrying `body` as JSON, decoding a JSON answer.
    async fn put<B: Serialize, T: DeserializeOwned>(
        &self,
        path: &str,
        body: &B,
    ) -> Result<T, ClientError> {
        let (request, body) = self.json_request(Method::PUT, path, body, REQUEST_TIMEOUT)?;
        self.send(request, body).await
    }

    /// A `POST path` request carrying `body` as JSON, bounded by `timeout`.
    fn json_post<B: Serialize>(
        &self,
        path: &str,
        body: &B,
        timeout: Duration,
    ) -> Result<(reqwest::RequestBuilder, Vec<u8>), ClientError> {
        self.json_request(Method::POST, path, body, timeout)
    }

    /// A `method path` request carrying `body` as JSON, bounded by
    /// `timeout`.
    fn json_request<B: Serialize>(
        &self,
        method: Method,
        path: &str,
        body: &B,
        timeout: Duration,
    ) -> Result<(reqwest::RequestBuilder, Vec<u8>), ClientError> {
        let body = serde_json::to_vec(body)
            .map_err(|error| ClientError::Server(format!("cannot encode the request: {error}")))?;
        let request = self
            .http
            .request(method, self.url(path))
            .header(CONTENT_TYPE, "application/json")
            .timeout(timeout);
        Ok((request, body))
    }

    /// `POST path` answered with `204 No Content`; any other answer is
    /// mapped as [`handle_json_response`] maps it.
    async fn post_no_content<B: Serialize>(&self, path: &str, body: &B) -> Result<(), ClientError> {
        let (request, body) = self.json_post(path, body, REQUEST_TIMEOUT)?;
        let response = self.send_raw(request, body).await?;
        if response.status() == reqwest::StatusCode::NO_CONTENT {
            return Ok(());
        }
        Err(
            match handle_json_response::<serde_json::Value>(response).await {
                Err(error) => error,
                Ok(_) => ClientError::Server("unexpected answer, expected no content".to_string()),
            },
        )
    }

    /// `GET path`, answered with raw bytes (a material blob).
    async fn get_bytes(&self, path: &str) -> Result<bytes::Bytes, ClientError> {
        let request = self
            .http
            .get(self.url(path))
            .timeout(MATERIAL_TRANSFER_TIMEOUT);
        let response = self.send_raw(request, Vec::new()).await?;
        if response.status() != reqwest::StatusCode::OK {
            return Err(
                match handle_json_response::<serde_json::Value>(response).await {
                    Err(error) => error,
                    Ok(_) => ClientError::Server("unexpected answer to a download".to_string()),
                },
            );
        }
        response
            .bytes()
            .await
            .map_err(|error| ClientError::Unavailable(error.to_string()))
    }

    /// `POST path` with a body of `content_type`, decoding a JSON answer.
    async fn post_raw<T: DeserializeOwned>(
        &self,
        path: &str,
        content_type: &str,
        body: Vec<u8>,
    ) -> Result<T, ClientError> {
        let request = self
            .http
            .request(Method::POST, self.url(path))
            .header(CONTENT_TYPE, content_type)
            .timeout(MATERIAL_TRANSFER_TIMEOUT);
        self.send(request, body).await
    }

    /// Builds the request, authenticates it — a controller signs the exact
    /// method, path with query and body bytes that go on the wire — and
    /// decodes the answer.
    async fn send<T: DeserializeOwned>(
        &self,
        request: reqwest::RequestBuilder,
        body: Vec<u8>,
    ) -> Result<T, ClientError> {
        let response = self.send_raw(request, body).await?;
        handle_json_response(response).await
    }

    /// [`Self::send`] without decoding the answer.
    async fn send_raw(
        &self,
        request: reqwest::RequestBuilder,
        body: Vec<u8>,
    ) -> Result<reqwest::Response, ClientError> {
        let mut request = request
            .body(body.clone())
            .build()
            .map_err(|error| ClientError::Unavailable(error.to_string()))?;
        let authorization = match &self.credential {
            Credential::Bearer(token) => Some(format!("Bearer {token}")),
            Credential::Signed(credential) => {
                let url = request.url();
                let path_and_query = match url.query() {
                    Some(query) => format!("{}?{query}", url.path()),
                    None => url.path().to_string(),
                };
                Some(credential.authorization(request.method().as_str(), &path_and_query, &body))
            }
            Credential::None => None,
        };
        if let Some(authorization) = authorization {
            let value =
                HeaderValue::from_str(&authorization).map_err(|_| ClientError::Unauthorized)?;
            request.headers_mut().insert(AUTHORIZATION, value);
        }
        self.http
            .execute(request)
            .await
            .map_err(|error| ClientError::Unavailable(error.to_string()))
    }
}

/// A client for one enrolled controller identity.
///
/// It holds the identity's private key and signs every request with it
/// ([`crate::pop`]); no secret ever travels.
#[derive(Debug, Clone)]
pub struct ControllerClient {
    transport: Transport,
    release_lease_timeout: Option<Duration>,
}

impl ControllerClient {
    /// A client presenting the persisted controller `credential`
    /// (`nsk.…`, see [`ControllerCredential`]) to the control plane at
    /// `base_url`. Anything that is not such a credential is sent as given
    /// and refused by the server.
    pub fn new(base_url: impl Into<String>, credential: impl Into<String>) -> Self {
        let credential = credential.into();
        let credential = match ControllerCredential::parse(&credential) {
            Some(parsed) => Credential::Signed(Box::new(parsed)),
            None => Credential::Bearer(credential),
        };
        Self {
            transport: Transport::new(base_url, credential),
            release_lease_timeout: None,
        }
    }

    /// The same identity, behaving as `options` say.
    pub fn with_options(self, options: &ClientOptions) -> Self {
        Self {
            transport: Transport::with_http(
                self.transport.base_url,
                self.transport.credential,
                options.http(),
            ),
            release_lease_timeout: options.release_lease_timeout,
        }
    }

    /// Generates a key pair, redeems a one-time enrollment code binding its
    /// public half, and returns a client for the new identity together with
    /// its details. Persist [`Self::credential`] to reconnect later.
    pub async fn enroll(
        base_url: impl Into<String>,
        enrollment_code: &str,
    ) -> Result<(Self, EnrollResponse), ClientError> {
        Self::enroll_with_options(base_url, enrollment_code, &ClientOptions::default()).await
    }

    /// [`Self::enroll`], the enrollment request and the returned client
    /// behaving as `options` say.
    pub async fn enroll_with_options(
        base_url: impl Into<String>,
        enrollment_code: &str,
        options: &ClientOptions,
    ) -> Result<(Self, EnrollResponse), ClientError> {
        let anonymous = Transport::with_http(base_url, Credential::None, options.http());
        let key = ControllerKey::generate();
        let request = super::pop::signed_enrollment_request(enrollment_code, &key);
        let enrolled: EnrollResponse = anonymous.post("/controller/v1/enroll", &request).await?;
        let credential = ControllerCredential::new(enrolled.controller_id.clone(), key);
        let client = Self {
            transport: Transport::with_http(
                anonymous.base_url,
                Credential::Signed(Box::new(credential)),
                anonymous.http,
            ),
            release_lease_timeout: options.release_lease_timeout,
        };
        Ok((client, enrolled))
    }

    /// The persistable credential of this identity (its id and private
    /// key), `None` for a client built from something else. A secret: store
    /// it `0600`, never log it.
    pub fn credential(&self) -> Option<String> {
        match &self.transport.credential {
            Credential::Signed(credential) => Some(credential.expose()),
            _ => None,
        }
    }

    /// `POST /controller/v1/key` — rotates to a freshly generated key and
    /// returns a client holding it. From the server's answer on, this
    /// client's key is refused.
    pub async fn rotate_key(&self) -> Result<(Self, RotateKeyResponse), ClientError> {
        let Credential::Signed(current) = &self.transport.credential else {
            return Err(ClientError::Unauthorized);
        };
        let key = ControllerKey::generate();
        let public_key = key.public_key();
        let request = RotateKeyRequest {
            proof: key.sign(&rotation_message(current.controller_id(), &public_key)),
            public_key,
        };
        let response: RotateKeyResponse =
            self.transport.post("/controller/v1/key", &request).await?;
        let credential = ControllerCredential::new(current.controller_id(), key);
        let client = Self {
            transport: Transport::with_http(
                self.transport.base_url.clone(),
                Credential::Signed(Box::new(credential)),
                self.transport.http.clone(),
            ),
            release_lease_timeout: self.release_lease_timeout,
        };
        Ok((client, response))
    }

    /// `POST /controller/v1/heartbeat` with an empty report.
    pub async fn heartbeat(&self) -> Result<HeartbeatResponse, ClientError> {
        self.heartbeat_reporting(&HeartbeatRequest::default()).await
    }

    /// `POST /controller/v1/heartbeat` carrying `report` (the image
    /// capability). The server keeps the last report; a heartbeat without
    /// one clears it.
    pub async fn heartbeat_reporting(
        &self,
        report: &HeartbeatRequest,
    ) -> Result<HeartbeatResponse, ClientError> {
        self.transport
            .post("/controller/v1/heartbeat", report)
            .await
    }

    /// `GET /controller/v1/runtime`: what the active catalogue starts tasks
    /// from, with the profile of `query`.
    pub async fn active_runtime(
        &self,
        query: &ActiveRuntimeQuery,
    ) -> Result<ActiveRuntime, ClientError> {
        self.transport
            .get("/controller/v1/runtime", query, Duration::ZERO)
            .await
    }

    /// `GET /controller/v1/task-egress`: the effective task egress
    /// allowlist of the instance and its revision.
    pub async fn task_egress(&self) -> Result<ControllerTaskEgress, ClientError> {
        self.transport
            .get("/controller/v1/task-egress", &(), Duration::ZERO)
            .await
    }

    /// `POST /controller/v1/secret-requests/claim`: the owner's secret
    /// requests that wait, each handed out once. Their values are in the
    /// answer; the caller never logs it.
    pub async fn claim_secret_requests(&self) -> Result<ClaimSecretRequestsResponse, ClientError> {
        self.transport
            .post(
                "/controller/v1/secret-requests/claim",
                &serde_json::json!({}),
            )
            .await
    }

    /// `POST /controller/v1/secret-requests/{id}/result`: what the
    /// controller did with request `id`.
    pub async fn send_secret_result(
        &self,
        id: &str,
        outcome: &SecretOutcome,
    ) -> Result<(), ClientError> {
        self.transport
            .post_no_content(
                &format!("/controller/v1/secret-requests/{id}/result"),
                outcome,
            )
            .await
    }

    /// `GET /controller/v1/component-files/{sha256}`: unverified bytes; the
    /// caller checks them against the hash.
    pub async fn component_file(&self, sha256: &str) -> Result<bytes::Bytes, ClientError> {
        self.transport
            .get_bytes(&format!("/controller/v1/component-files/{sha256}"))
            .await
    }

    /// `POST /controller/v1/lease`.
    pub async fn acquire_lease(&self, ttl_secs: Option<u64>) -> Result<LeaseView, ClientError> {
        self.transport
            .post("/controller/v1/lease", &AcquireLeaseRequest { ttl_secs })
            .await
    }

    /// `POST /controller/v1/lease/renew`.
    pub async fn renew_lease(
        &self,
        epoch: u64,
        ttl_secs: Option<u64>,
    ) -> Result<LeaseView, ClientError> {
        self.transport
            .post(
                "/controller/v1/lease/renew",
                &LeaseEpochRequest { epoch, ttl_secs },
            )
            .await
    }

    /// `POST /controller/v1/lease/release`, bounded by the
    /// [`ClientOptions::release_lease_timeout`] when one was set.
    pub async fn release_lease(&self, epoch: u64) -> Result<LeaseView, ClientError> {
        self.transport
            .post_within(
                "/controller/v1/lease/release",
                &LeaseEpochRequest {
                    epoch,
                    ttl_secs: None,
                },
                self.release_lease_timeout.unwrap_or(REQUEST_TIMEOUT),
            )
            .await
    }

    /// `GET /controller/v1/commands` — without `since` the whole desired
    /// state at once; with the cursor of the last response applied, what
    /// changed since, waiting up to `wait_secs` for a change.
    pub async fn commands(
        &self,
        wait_secs: u64,
        since: Option<u64>,
    ) -> Result<CommandsResponse, ClientError> {
        self.transport
            .get(
                "/controller/v1/commands",
                &CommandsQuery {
                    wait_secs: Some(wait_secs),
                    since,
                },
                Duration::from_secs(wait_secs),
            )
            .await
    }

    /// `POST /controller/v1/acks`.
    pub async fn acknowledge(&self, acks: Vec<CommandAck>) -> Result<AckResponse, ClientError> {
        self.transport
            .post("/controller/v1/acks", &AckRequest { acks })
            .await
    }

    /// `POST /controller/v1/reports`.
    pub async fn report(&self, report: &ReportRequest) -> Result<ReportResponse, ClientError> {
        self.transport.post("/controller/v1/reports", report).await
    }

    /// `POST /controller/v1/tasks/:task_id/runner-credentials`.
    pub async fn issue_runner_credential(
        &self,
        task_id: &str,
        request: &RunnerCredentialRequest,
    ) -> Result<RunnerCredentialResponse, ClientError> {
        self.transport
            .post(
                &format!("/controller/v1/tasks/{task_id}/runner-credentials"),
                request,
            )
            .await
    }

    /// `POST /controller/v1/tasks/:task_id/reader-credentials`: the
    /// credential of a read-only runner for a stopped task an owner is
    /// reading (D63). Refused unless the control plane wants the reader.
    pub async fn issue_reader_credential(
        &self,
        task_id: &str,
        request: &RunnerCredentialRequest,
    ) -> Result<RunnerCredentialResponse, ClientError> {
        self.transport
            .post(
                &format!("/controller/v1/tasks/{task_id}/reader-credentials"),
                request,
            )
            .await
    }

    /// `POST /controller/v1/observer-worker-credentials`.
    pub async fn issue_observer_worker_credential(
        &self,
        request: &ObserverWorkerCredentialRequest,
    ) -> Result<ObserverWorkerCredentialResponse, ClientError> {
        self.transport
            .post("/controller/v1/observer-worker-credentials", request)
            .await
    }

    /// `POST /controller/v1/observer-worker-credentials/revoke`.
    pub async fn revoke_observer_worker_credential(
        &self,
        request: &ObserverWorkerCredentialRequest,
    ) -> Result<(), ClientError> {
        self.transport
            .post_no_content("/controller/v1/observer-worker-credentials/revoke", request)
            .await
    }

    /// `GET /controller/v1/tasks/:task_id/launch-spec`: the task's sealed
    /// launch spec for `generation`, as JSON. The caller checks its digest.
    pub async fn fetch_launch_spec(
        &self,
        task_id: &str,
        generation: u64,
    ) -> Result<serde_json::Value, ClientError> {
        self.transport
            .get(
                &format!("/controller/v1/tasks/{task_id}/launch-spec"),
                &LaunchSpecQuery { generation },
                Duration::ZERO,
            )
            .await
    }

    /// `PUT /controller/v1/tasks/:task_id/environment`: pins the
    /// environment the controller assembled for the task.
    pub async fn report_environment(
        &self,
        task_id: &str,
        report: &EnvironmentReport,
    ) -> Result<EnvironmentReportResponse, ClientError> {
        self.transport
            .put(
                &format!("/controller/v1/tasks/{task_id}/environment"),
                report,
            )
            .await
    }
}

/// A client for one runner incarnation.
#[derive(Debug, Clone)]
pub struct RunnerClient {
    transport: Transport,
}

impl RunnerClient {
    /// A client presenting the runner `credential` (read from its mounted
    /// file) to the control plane at `base_url`. It follows no redirect: a
    /// runner may serve a control plane that is not trusted (R16, R17).
    pub fn new(base_url: impl Into<String>, credential: impl Into<String>) -> Self {
        let options = ClientOptions {
            refuse_redirects: true,
            ..ClientOptions::default()
        };
        Self {
            transport: Transport::with_http(
                base_url,
                Credential::Bearer(credential.into()),
                options.http(),
            ),
        }
    }

    /// `POST /runner/v1/snapshots`. A snapshot larger than the route takes
    /// is refused with `413`, which reads as the request error
    /// [`SNAPSHOT_TOO_LARGE`].
    pub async fn snapshot(
        &self,
        request: &RunnerSnapshotRequest,
    ) -> Result<RunnerSnapshotResponse, ClientError> {
        let (http_request, body) =
            self.transport
                .json_post("/runner/v1/snapshots", request, REQUEST_TIMEOUT)?;
        let response = self.transport.send_raw(http_request, body).await?;
        if response.status() == reqwest::StatusCode::PAYLOAD_TOO_LARGE {
            return Err(ClientError::Request {
                code: SNAPSHOT_TOO_LARGE.to_string(),
                message: "the snapshot is larger than the control plane takes".to_string(),
            });
        }
        handle_json_response(response).await
    }

    /// `GET /runner/v1/poll` — waits up to `wait_secs` for an answer to
    /// `pending_input_id` or a directive other than `continue`.
    pub async fn poll(
        &self,
        pending_input_id: Option<&str>,
        wait_secs: u64,
    ) -> Result<RunnerPollResponse, ClientError> {
        self.poll_with(&RunnerPollQuery {
            pending_input_id: pending_input_id.map(str::to_string),
            wait_secs: Some(wait_secs),
            ..RunnerPollQuery::default()
        })
        .await
    }

    /// `GET /runner/v1/poll` with every option of [`RunnerPollQuery`].
    pub async fn poll_with(
        &self,
        query: &RunnerPollQuery,
    ) -> Result<RunnerPollResponse, ClientError> {
        let wait = Duration::from_secs(query.wait_secs.unwrap_or(0));
        self.transport.get("/runner/v1/poll", query, wait).await
    }

    /// `GET /runner/v1/launch-spec`: the task's sealed launch spec, for a
    /// working runner's first start. The caller checks its digest.
    pub async fn launch_spec(&self) -> Result<serde_json::Value, ClientError> {
        self.transport
            .get("/runner/v1/launch-spec", &(), Duration::ZERO)
            .await
    }

    /// `POST /runner/v1/renew`.
    pub async fn renew(&self) -> Result<RunnerRenewResponse, ClientError> {
        self.transport
            .post("/runner/v1/renew", &serde_json::json!({}))
            .await
    }

    /// `POST /runner/v1/usage` — the latest usage limits of one harness;
    /// they replace what the control plane held for it.
    pub async fn report_usage(&self, report: &HarnessUsageReport) -> Result<(), ClientError> {
        self.transport
            .post_no_content("/runner/v1/usage", report)
            .await
    }

    /// `POST /runner/v1/conversation-pages/:request_id`.
    pub async fn upload_conversation_page(
        &self,
        request_id: &str,
        page: &ConversationPage,
    ) -> Result<ConversationPageAccepted, ClientError> {
        self.transport
            .post(&format!("/runner/v1/conversation-pages/{request_id}"), page)
            .await
    }

    /// `POST /runner/v1/execution-events/:request_id`.
    pub async fn upload_execution_events(
        &self,
        request_id: &str,
        page: &ExecutionEventsPage,
    ) -> Result<ConversationPageAccepted, ClientError> {
        self.transport
            .post(&format!("/runner/v1/execution-events/{request_id}"), page)
            .await
    }

    /// `POST /runner/v1/execution-details/:request_id`.
    pub async fn upload_execution_details(
        &self,
        request_id: &str,
        details: &ExecutionDetails,
    ) -> Result<ConversationPageAccepted, ClientError> {
        self.transport
            .post(
                &format!("/runner/v1/execution-details/{request_id}"),
                details,
            )
            .await
    }

    /// `POST /runner/v1/execution-states/:request_id`. A state larger than
    /// the route takes is refused with `413`, which reads as the request
    /// error [`STATE_TOO_LARGE`]: sending it again cannot succeed.
    pub async fn upload_execution_state(
        &self,
        request_id: &str,
        state: &ExecutionState,
    ) -> Result<ConversationPageAccepted, ClientError> {
        let (request, body) = self.transport.json_post(
            &format!("/runner/v1/execution-states/{request_id}"),
            state,
            REQUEST_TIMEOUT,
        )?;
        let response = self.transport.send_raw(request, body).await?;
        if response.status() == reqwest::StatusCode::PAYLOAD_TOO_LARGE {
            return Err(ClientError::Request {
                code: STATE_TOO_LARGE.to_string(),
                message: "the state is larger than the control plane takes".to_string(),
            });
        }
        handle_json_response(response).await
    }

    /// `POST /runner/v1/conductor-reads/:request_id`.
    pub async fn upload_conductor_read(
        &self,
        request_id: &str,
        view: &impl Serialize,
    ) -> Result<ConversationPageAccepted, ClientError> {
        self.transport
            .post(&format!("/runner/v1/conductor-reads/{request_id}"), view)
            .await
    }

    /// `POST /runner/v1/relay-failures/:request_id` — the read an owner
    /// waits for cannot be answered.
    pub async fn upload_relay_failure(
        &self,
        request_id: &str,
        failure: &RelayFailure,
    ) -> Result<ConversationPageAccepted, ClientError> {
        self.transport
            .post(&format!("/runner/v1/relay-failures/{request_id}"), failure)
            .await
    }

    /// `GET /runner/v1/materials/:material_id` — a material of this
    /// runner's task, with its manifest.
    pub async fn material(&self, material_id: &str) -> Result<MaterialView, ClientError> {
        self.transport
            .get(
                &format!("/runner/v1/materials/{material_id}"),
                &(),
                Duration::ZERO,
            )
            .await
    }

    /// `GET /runner/v1/materials/:material_id/blobs/:sha256` — unverified
    /// bytes; the caller checks them against the manifest.
    pub async fn material_blob(
        &self,
        material_id: &str,
        sha256: &str,
    ) -> Result<bytes::Bytes, ClientError> {
        self.transport
            .get_bytes(&format!(
                "/runner/v1/materials/{material_id}/blobs/{sha256}"
            ))
            .await
    }

    /// `POST /runner/v1/materials/:material_id/ack`.
    pub async fn ack_material(
        &self,
        material_id: &str,
        manifest_digest: &str,
    ) -> Result<MaterialAckResponse, ClientError> {
        self.transport
            .post(
                &format!("/runner/v1/materials/{material_id}/ack"),
                &MaterialAckRequest {
                    manifest_digest: manifest_digest.to_string(),
                },
            )
            .await
    }

    /// `POST /runner/v1/materials` — publishes an encoded bundle from the
    /// task's outbox.
    pub async fn publish_material(
        &self,
        bundle: Vec<u8>,
    ) -> Result<MaterialUploadResponse, ClientError> {
        self.transport
            .post_raw("/runner/v1/materials", BUNDLE_CONTENT_TYPE, bundle)
            .await
    }

    /// `POST /runner/v1/commands/:command_id/ack`.
    pub async fn ack_command(
        &self,
        command_id: &str,
        applied: bool,
        detail: Option<String>,
    ) -> Result<OperatorCommandAckResponse, ClientError> {
        self.transport
            .post(
                &format!("/runner/v1/commands/{command_id}/ack"),
                &OperatorCommandAckRequest { applied, detail },
            )
            .await
    }

    /// `POST /runner/v1/inputs/:input_id/ack`.
    pub async fn ack_input(
        &self,
        input_id: &str,
        accepted: bool,
        detail: Option<String>,
    ) -> Result<InputAckResponse, ClientError> {
        self.transport
            .post(
                &format!("/runner/v1/inputs/{input_id}/ack"),
                &InputAckRequest { accepted, detail },
            )
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    /// The control plane refuses a snapshot over its size limit with a bare
    /// `413`; the runner's client reads that as its own request error, not as
    /// a failure of the connection or of the server.
    #[tokio::test]
    async fn a_snapshot_refused_with_413_is_the_request_error_snapshot_too_large() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buffer = vec![0u8; 65536];
            let _ = socket.read(&mut buffer).await;
            let _ = socket
                .write_all(
                    b"HTTP/1.1 413 Payload Too Large\r\ncontent-length: 0\r\nconnection: close\r\n\r\n",
                )
                .await;
        });
        let request: RunnerSnapshotRequest = serde_json::from_value(serde_json::json!({
            "snapshot_sequence": 1,
            "execution_status": "running",
            "event_cursor": 1,
            "observed_at": chrono::Utc::now(),
        }))
        .unwrap();

        let error = RunnerClient::new(url, "token")
            .snapshot(&request)
            .await
            .unwrap_err();

        assert!(
            matches!(&error, ClientError::Request { code, .. } if code == SNAPSHOT_TOO_LARGE),
            "{error:?}"
        );
    }
}
