//! The owner's secrets: set, remove and list, sent to the store of the
//! instance's backend.
//!
//! The server never connects to its controller, so a request that the
//! controller must do waits in memory until the controller that holds the
//! lease claims it. Queuing a request ends the controller's commands
//! long-poll, and each commands read of the lease holder says that requests
//! wait ([`CommandsResponse::secret_requests`]). The controller claims them,
//! does each one and sends the outcome, which completes the owner's call.
//!
//! Nothing of a request goes to a task record, the event log, a delivery
//! cursor or a file: the value lives in memory for one request. A request
//! that no outcome answers in time is dropped; the owner runs the command
//! again.
//!
//! Where a value goes depends on the backend of the controller that starts
//! tasks ([`SecretRoute::of`]):
//!
//! | backend | `runner` | `automation` |
//! | --- | --- | --- |
//! | Kubernetes | controller patches the task Secret | controller patches `narsor-observer-secrets` |
//! | local or Docker | controller writes its token store | the server writes its automations directory |

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};

use narsor_protocol::controller::{
    ClaimSecretRequestsResponse, EgressAppliesTo, SecretBackend, SecretChangeView, SecretListing,
    SecretOp, SecretOutcome, SecretRefusal, SecretRequest, SecretRuntime, SecretStoreView,
    SecretValue, SecretsView, StoredSecretName, CONTROLLER_UNAVAILABLE, INVALID_SECRET_REQUEST,
};
use narsor_protocol::identifier::is_reference_name;
use narsor_shared::automation_secrets::AutomationSecretsDir;
use narsor_shared::secret_files::SecretFiles;
use tokio::sync::{oneshot, watch};

use crate::controller_protocol::credentials::ControllerIdentity;
use crate::controller_protocol::error::{ProtocolError, ProtocolResult};
use crate::controller_protocol::service::ProtocolService;

/// Why a secret request of the owner did not complete. No variant carries a
/// value.
#[derive(Debug)]
pub enum SecretRequestError {
    /// Refused before anything was tried (a bad name, no controller known),
    /// or a failure of the server itself.
    Protocol(ProtocolError),
    /// The store refused the write; nothing changed. `kubectl` stores the
    /// key by hand.
    Refused {
        reason: SecretRefusal,
        kubectl: String,
    },
    /// The store failed for another reason.
    Failed { message: String },
    /// No outcome came in time. `claimed` tells whether a controller took
    /// the request: if it did, the value may or may not be stored.
    TimedOut { claimed: bool },
}

impl From<ProtocolError> for SecretRequestError {
    fn from(error: ProtocolError) -> Self {
        Self::Protocol(error)
    }
}

impl SecretRequestError {
    /// The text for the owner of a request that timed out.
    pub fn timeout_message(claimed: bool) -> &'static str {
        if claimed {
            "the controller took the request but sent no answer in time: the value may or may \
             not be stored; check with `narsor-cli secret list`"
        } else {
            "no controller took the request in time, so nothing was stored: the controller may \
             be stopped, starting, or older than the server; run the command again"
        }
    }
}

/// Where a value of one runtime goes, for the backend of the instance. Set,
/// remove and list all choose with this one function.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SecretRoute {
    /// The controller does it.
    Controller,
    /// The server writes its own automations directory.
    ServerDirectory,
}

impl SecretRoute {
    fn of(backend: SecretBackend, runtime: SecretRuntime) -> Self {
        match (backend, runtime) {
            (SecretBackend::Local, SecretRuntime::Automation) => Self::ServerDirectory,
            (SecretBackend::Kubernetes, _) | (SecretBackend::Local, SecretRuntime::Runner) => {
                Self::Controller
            }
        }
    }
}

/// The secret requests that wait for a controller, in memory only.
#[derive(Default)]
pub(in crate::controller_protocol::service) struct SecretRequests {
    queue: Mutex<Queue>,
    /// Counts the requests queued; a commands long-poll wakes on a change.
    wakes: watch::Sender<u64>,
}

#[derive(Default)]
struct Queue {
    next: u64,
    /// By sequence number: the order the controller does them in.
    waiting: BTreeMap<u64, Waiting>,
    /// The last sequence number each controller was told of, by controller
    /// id: a commands read answers at once only for requests newer than it.
    announced: HashMap<String, u64>,
}

struct Waiting {
    id: String,
    op: SecretOp,
    /// The controller that claimed it; only that one may answer.
    claimed_by: Option<String>,
    reply: Option<oneshot::Sender<SecretOutcome>>,
}

impl Queue {
    fn position(&self, id: &str) -> Option<u64> {
        self.waiting
            .iter()
            .find(|(_, waiting)| waiting.id == id)
            .map(|(sequence, _)| *sequence)
    }
}

impl SecretRequests {
    fn lock(&self) -> std::sync::MutexGuard<'_, Queue> {
        self.queue
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Queues `op`; its id and the channel of its outcome.
    fn open(&self, op: SecretOp) -> (String, oneshot::Receiver<SecretOutcome>) {
        let (reply, outcome) = oneshot::channel();
        let id = {
            let mut queue = self.lock();
            queue.next += 1;
            let sequence = queue.next;
            let id = format!("secret-{}", uuid::Uuid::new_v4().simple());
            queue.waiting.insert(
                sequence,
                Waiting {
                    id: id.clone(),
                    op,
                    claimed_by: None,
                    reply: Some(reply),
                },
            );
            id
        };
        self.wakes
            .send_modify(|count| *count = count.wrapping_add(1));
        (id, outcome)
    }

    /// Drops the request `id` (answered, or its owner gave up); whether a
    /// controller had claimed it.
    fn close(&self, id: &str) -> bool {
        let mut queue = self.lock();
        queue
            .position(id)
            .and_then(|sequence| queue.waiting.remove(&sequence))
            .is_some_and(|waiting| waiting.claimed_by.is_some())
    }

    /// What waits for `controller` as of now.
    fn pending_for(&self, controller: &str) -> PendingSecrets {
        let queue = self.lock();
        let told = queue.announced.get(controller).copied().unwrap_or(0);
        let mut unclaimed = queue
            .waiting
            .iter()
            .filter(|(_, waiting)| waiting.claimed_by.is_none());
        let waiting = unclaimed.clone().next().is_some();
        let new = unclaimed.any(|(sequence, _)| *sequence > told);
        PendingSecrets {
            waiting,
            new,
            upto: queue.next,
        }
    }

    /// Notes that `controller` was told of every request up to `upto`.
    fn announced(&self, controller: &str, upto: u64) {
        let mut queue = self.lock();
        let told = queue.announced.entry(controller.to_string()).or_default();
        *told = (*told).max(upto);
    }

    /// Hands every unclaimed request to `controller`, in order.
    fn claim(&self, controller: &str) -> Vec<SecretRequest> {
        let mut queue = self.lock();
        queue
            .waiting
            .values_mut()
            .filter(|waiting| waiting.claimed_by.is_none())
            .map(|waiting| {
                waiting.claimed_by = Some(controller.to_string());
                SecretRequest {
                    id: waiting.id.clone(),
                    op: waiting.op.clone(),
                }
            })
            .collect()
    }

    /// Completes request `id` with `outcome`, if `controller` claimed it.
    fn finish(&self, controller: &str, id: &str, outcome: SecretOutcome) -> bool {
        let reply = {
            let mut queue = self.lock();
            let Some(sequence) = queue.position(id) else {
                return false;
            };
            let waiting = queue.waiting.get_mut(&sequence).expect("found above");
            if waiting.claimed_by.as_deref() != Some(controller) {
                return false;
            }
            waiting.reply.take()
        };
        reply.is_some_and(|reply| reply.send(outcome).is_ok())
    }

    pub(in crate::controller_protocol::service) fn wakes(&self) -> watch::Receiver<u64> {
        self.wakes.subscribe()
    }
}

/// What waits for one controller, as one commands read saw it.
#[derive(Debug, Clone, Copy)]
pub(in crate::controller_protocol::service) struct PendingSecrets {
    /// Unclaimed requests wait: the flag of the response.
    pub(in crate::controller_protocol::service) waiting: bool,
    /// One of them is newer than the controller was told of: the read
    /// answers at once.
    pub(in crate::controller_protocol::service) new: bool,
    /// The last request queued when the read looked.
    upto: u64,
}

/// Drops its request when the owner's call ends in any way, so a call that
/// timed out or whose client left leaves nothing behind.
struct QueuedRequest<'a> {
    requests: &'a SecretRequests,
    id: String,
}

impl Drop for QueuedRequest<'_> {
    fn drop(&mut self) {
        self.requests.close(&self.id);
    }
}

impl ProtocolService {
    /// Returns the service with the directory of the automations' secrets
    /// that the server prepared and hands to its worker. On a local backend
    /// the server writes the automations' values there itself.
    pub fn with_automation_secrets(mut self, secrets: AutomationSecretsDir) -> Self {
        self.automation_secrets = Some(secrets);
        self
    }

    /// Stores `value` under `name` for `runtime`; answers once the store has
    /// it.
    pub async fn set_secret(
        self: &Arc<Self>,
        runtime: SecretRuntime,
        name: &str,
        value: SecretValue,
    ) -> Result<SecretChangeView, SecretRequestError> {
        check_name(name)?;
        if value.expose().is_empty() {
            return Err(ProtocolError::bad_request(
                INVALID_SECRET_REQUEST,
                format!("the value of secret '{name}' is empty; nothing was stored"),
            )
            .into());
        }
        let backend = self.secret_backend_blocking().await?;
        let store = match SecretRoute::of(backend, runtime) {
            SecretRoute::ServerDirectory => {
                let files = self.automation_files()?;
                let name = name.to_string();
                self.on_directory(move |files| files.set(&name, value.expose()), files)
                    .await?
                    .0
            }
            SecretRoute::Controller => {
                let op = SecretOp::Set {
                    runtime,
                    name: name.to_string(),
                    value,
                };
                match self.ask_controller(op).await? {
                    SecretOutcome::Stored { store } => store,
                    outcome => return Err(unexpected(outcome)),
                }
            }
        };
        tracing::info!(runtime = runtime.as_str(), name, "secrets: value stored");
        Ok(SecretChangeView {
            runtime,
            name: name.to_string(),
            store,
        })
    }

    /// Removes the value of `name` for `runtime`. A name with no value is
    /// not an error.
    pub async fn remove_secret(
        self: &Arc<Self>,
        runtime: SecretRuntime,
        name: &str,
    ) -> Result<SecretChangeView, SecretRequestError> {
        check_name(name)?;
        let backend = self.secret_backend_blocking().await?;
        let store = match SecretRoute::of(backend, runtime) {
            SecretRoute::ServerDirectory => {
                let files = self.automation_files()?;
                let name = name.to_string();
                self.on_directory(move |files| files.remove(&name), files)
                    .await?
                    .0
            }
            SecretRoute::Controller => {
                let op = SecretOp::Remove {
                    runtime,
                    name: name.to_string(),
                };
                match self.ask_controller(op).await? {
                    SecretOutcome::Removed { store } => store,
                    outcome => return Err(unexpected(outcome)),
                }
            }
        };
        tracing::info!(runtime = runtime.as_str(), name, "secrets: value removed");
        Ok(SecretChangeView {
            runtime,
            name: name.to_string(),
            store,
        })
    }

    /// The names that the stores hold, never a value. A store whose names
    /// cannot be read is named with its problem; the other store's names
    /// still come. When the controller sends no list, the call fails only
    /// on Kubernetes, where the controller holds both stores.
    pub async fn list_secrets(self: &Arc<Self>) -> Result<SecretsView, SecretRequestError> {
        let backend = self.secret_backend_blocking().await?;
        let automation_route = SecretRoute::of(backend, SecretRuntime::Automation);
        let (runner, automation) = match self.ask_controller(SecretOp::List).await {
            Ok(SecretOutcome::Listed { runner, automation }) => (runner, automation),
            Ok(outcome) => return Err(unexpected(outcome)),
            // The server still lists its own automations directory.
            Err(error) if automation_route == SecretRoute::ServerDirectory => {
                let problem = match error {
                    SecretRequestError::Refused { reason, .. } => reason.explanation().to_string(),
                    SecretRequestError::Failed { message } => message,
                    SecretRequestError::TimedOut { .. } => {
                        "the controller sent no list in time: it may be stopped, starting, or \
                         older than the server"
                            .to_string()
                    }
                    SecretRequestError::Protocol(error) => return Err(error.into()),
                };
                let runner = SecretListing {
                    store: String::new(),
                    names: Vec::new(),
                    problem: Some(problem),
                };
                (runner, None)
            }
            Err(error) => return Err(error),
        };
        let automation = match automation_route {
            SecretRoute::ServerDirectory => {
                let files = self.automation_files()?;
                let store = directory_label(&files);
                let names = self.on_directory(|files| files.names(), files).await;
                match names {
                    Ok((_, names)) => SecretListing {
                        store,
                        names,
                        problem: None,
                    },
                    Err(SecretRequestError::Failed { message }) => SecretListing {
                        store,
                        names: Vec::new(),
                        problem: Some(message),
                    },
                    Err(error) => return Err(error),
                }
            }
            SecretRoute::Controller => automation.unwrap_or_else(|| SecretListing {
                store: String::new(),
                names: Vec::new(),
                problem: Some("the controller did not list the automations' secrets".into()),
            }),
        };
        let mut stores = Vec::new();
        let mut stored = Vec::new();
        for (runtime, listing) in [
            (SecretRuntime::Runner, runner),
            (SecretRuntime::Automation, automation),
        ] {
            stored.extend(
                listing
                    .names
                    .into_iter()
                    .map(|name| StoredSecretName { runtime, name }),
            );
            stores.push(SecretStoreView {
                runtime,
                store: listing.store,
                problem: listing.problem,
            });
        }
        stored.sort();
        Ok(SecretsView {
            backend,
            stores,
            stored,
        })
    }

    /// `POST /controller/v1/secret-requests/claim`: every secret request that
    /// waits, to the lease holder only. Each is handed out once.
    pub fn claim_secret_requests(
        &self,
        identity: &ControllerIdentity,
    ) -> ProtocolResult<ClaimSecretRequestsResponse> {
        self.require_lease(identity)?;
        Ok(ClaimSecretRequestsResponse {
            requests: self.secret_requests.claim(&identity.controller_id),
        })
    }

    /// `POST /controller/v1/secret-requests/{id}/result`: the outcome of a
    /// request that this controller claimed. A request that another
    /// controller claimed, or whose owner no longer waits, is `NotFound`.
    pub fn finish_secret_request(
        &self,
        identity: &ControllerIdentity,
        id: &str,
        outcome: SecretOutcome,
    ) -> ProtocolResult<()> {
        if self
            .secret_requests
            .finish(&identity.controller_id, id, outcome)
        {
            Ok(())
        } else {
            Err(ProtocolError::NotFound)
        }
    }

    /// For a commands read of the lease holder `controller`: what secret
    /// requests wait for it.
    pub(in crate::controller_protocol::service) fn secret_requests_pending(
        &self,
        controller: &str,
    ) -> PendingSecrets {
        self.secret_requests.pending_for(controller)
    }

    /// Notes that a commands response told `controller` of what `pending`
    /// saw.
    pub(in crate::controller_protocol::service) fn secret_requests_announced(
        &self,
        controller: &str,
        pending: PendingSecrets,
    ) {
        self.secret_requests.announced(controller, pending.upto);
    }

    /// Queues `op` for the controller and waits for its outcome, up to the
    /// configured time. The request is dropped however the wait ends.
    async fn ask_controller(&self, op: SecretOp) -> Result<SecretOutcome, SecretRequestError> {
        let (id, outcome) = self.secret_requests.open(op);
        let queued = QueuedRequest {
            requests: &self.secret_requests,
            id,
        };
        match tokio::time::timeout(self.config.secret_request_timeout, outcome).await {
            Ok(Ok(SecretOutcome::Refused { reason, kubectl })) => {
                Err(SecretRequestError::Refused { reason, kubectl })
            }
            Ok(Ok(SecretOutcome::Failed { message })) => {
                Err(SecretRequestError::Failed { message })
            }
            Ok(Ok(outcome)) => Ok(outcome),
            Ok(Err(_)) | Err(_) => {
                let claimed = self.secret_requests.close(&queued.id);
                Err(SecretRequestError::TimedOut { claimed })
            }
        }
    }

    /// The backend of the controller that starts tasks, from its last
    /// report. Refused with `409 controller_unavailable` when no controller
    /// reported one.
    async fn secret_backend_blocking(self: &Arc<Self>) -> Result<SecretBackend, ProtocolError> {
        self.run_blocking(|service| service.secret_backend()).await
    }

    fn secret_backend(&self) -> ProtocolResult<SecretBackend> {
        let capability = self
            .target_controller()?
            .and_then(|record| record.image_capability);
        match EgressAppliesTo::of(capability.as_ref()) {
            EgressAppliesTo::Kubernetes => Ok(SecretBackend::Kubernetes),
            EgressAppliesTo::Local => Ok(SecretBackend::Local),
            EgressAppliesTo::Unknown => Err(ProtocolError::conflict(
                CONTROLLER_UNAVAILABLE,
                "no controller of this instance reported how it runs tasks yet, so the store \
                 of the secret is not known: start the instance's controller and run the \
                 command again",
            )),
        }
    }

    fn automation_files(&self) -> Result<SecretFiles, SecretRequestError> {
        self.automation_secrets
            .clone()
            .map(SecretFiles::automations)
            .ok_or_else(|| SecretRequestError::Failed {
                message: "this server keeps no directory for the automations' secrets".into(),
            })
    }

    /// Runs `work` on the automations directory off the async workers; the
    /// store label with what `work` gave, or `Failed` with the file error
    /// (which names the path, never a value).
    async fn on_directory<T: Send + 'static>(
        self: &Arc<Self>,
        work: impl FnOnce(&SecretFiles) -> Result<T, narsor_shared::secret_files::SecretError>
            + Send
            + 'static,
        files: SecretFiles,
    ) -> Result<(String, T), SecretRequestError> {
        let label = directory_label(&files);
        let done = self
            .run_blocking(move |_| Ok(work(&files).map_err(|error| error.to_string())))
            .await?;
        done.map(|value| (label, value))
            .map_err(|message| SecretRequestError::Failed { message })
    }
}

/// The store label of the server's automations directory.
fn directory_label(files: &SecretFiles) -> String {
    format!("the server's directory {}", files.dir().display())
}

fn check_name(name: &str) -> Result<(), SecretRequestError> {
    if is_reference_name(name) {
        Ok(())
    } else {
        Err(ProtocolError::bad_request(
            INVALID_SECRET_REQUEST,
            format!(
                "'{name}' is not a secret name: use letters, digits, '-', '_' and '.', not \
                 starting with '.'"
            ),
        )
        .into())
    }
}

/// An outcome that does not answer the operation (an older or newer
/// controller).
fn unexpected(outcome: SecretOutcome) -> SecretRequestError {
    let kind = match outcome {
        SecretOutcome::Stored { .. } => "stored",
        SecretOutcome::Removed { .. } => "removed",
        SecretOutcome::Listed { .. } => "listed",
        SecretOutcome::Refused { .. } => "refused",
        SecretOutcome::Failed { .. } => "failed",
        SecretOutcome::Unrecognized => "unknown",
    };
    SecretRequestError::Failed {
        message: format!("the controller answered with an outcome that does not fit: {kind}"),
    }
}

#[cfg(test)]
#[path = "secrets_tests.rs"]
mod tests;
