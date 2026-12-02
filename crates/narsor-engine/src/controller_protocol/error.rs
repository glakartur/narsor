//! Refusals of the control-plane protocol and their HTTP shape.
//!
//! Authentication refusals and "not found" carry **no body** (the existing
//! API's rule): a caller cannot tell a wrong credential from a missing one,
//! nor a task of another backend or owner from one that does not exist.
//! Everything a legitimate caller can act on — a fenced lease, a stale
//! generation, an obsolete input — is a `409` (or `400`) with a stable
//! machine-readable `code`, in the same [`RequestErrorResponse`] shape the
//! rest of the API uses.

use std::time::Duration;

use crate::orchestration::OrchestrationError;

/// The `code` of the `503` that answers a runner when the control plane's
/// store fails.
pub const STORE_UNAVAILABLE: &str = "store_unavailable";

/// The fixed text of that answer. It carries no path and no error text: the
/// error goes to the log only.
const STORE_UNAVAILABLE_MESSAGE: &str = "the control plane store is unavailable; try again later";

/// The `code` of the `503` that answers a runner request over an admission
/// limit: too many runner requests are in flight.
pub const OVERLOADED: &str = "overloaded";

const OVERLOADED_MESSAGE: &str =
    "the control plane has too many runner requests in flight; try again later";

/// The `code` of the `503` that answers a runner request whose store work
/// did not end within the time limit. The work goes on in the background.
pub const SLOW_STORE: &str = "slow_store";

const SLOW_STORE_MESSAGE: &str = "the control plane store is slow; try again later";

/// Why a protocol request was refused.
#[derive(Debug)]
pub enum ProtocolError {
    /// No, a wrong, a revoked or an outdated credential. Bare `401`.
    Unauthorized,
    /// The caller is authenticated but may not do this (an owner who is not
    /// the installation's operator). Bare `403`.
    Forbidden,
    /// The thing does not exist *for this caller*. Bare `404`.
    NotFound,
    /// The request is malformed. `400` with a reason.
    BadRequest {
        /// Stable reason code.
        code: &'static str,
        /// Explanation without secrets.
        message: String,
    },
    /// The request conflicts with current state. `409` with a reason.
    Conflict {
        /// Stable reason code.
        code: &'static str,
        /// Explanation without secrets.
        message: String,
    },
    /// Something that should answer did not (a live runner that missed its
    /// deadline). `503` with a reason; the caller may retry.
    Unavailable {
        /// Stable reason code.
        code: &'static str,
        /// Explanation without secrets.
        message: String,
        /// How long the caller should wait before it retries; sent as the
        /// `Retry-After` header.
        retry_after: Option<Duration>,
    },
    /// The file store failed (a persistence or lock error). Bare `500`,
    /// details in the log only, on owner and controller routes. Runner
    /// routes answer it as [`Self::store_unavailable`], which tells the
    /// runner to wait and send again.
    Store(String),
    /// The server failed. Bare `500`, details in the log only.
    Internal(String),
}

impl ProtocolError {
    /// Constructs a typed conflict for an owner/controller/runner request.
    pub fn conflict(code: &'static str, message: impl Into<String>) -> Self {
        Self::Conflict {
            code,
            message: message.into(),
        }
    }

    /// Constructs a retryable service-unavailable response.
    pub fn unavailable(code: &'static str, message: impl Into<String>) -> Self {
        Self::Unavailable {
            code,
            message: message.into(),
            retry_after: None,
        }
    }

    /// The answer a runner gets when the store fails: `503` with the fixed
    /// text of [`STORE_UNAVAILABLE`] and the delay before it tries again.
    pub fn store_unavailable(retry_after: Duration) -> Self {
        Self::Unavailable {
            code: STORE_UNAVAILABLE,
            message: STORE_UNAVAILABLE_MESSAGE.to_string(),
            retry_after: Some(retry_after),
        }
    }

    /// The answer a runner gets over an admission limit: `503` and the delay
    /// before it tries again.
    pub fn overloaded(retry_after: Duration) -> Self {
        Self::Unavailable {
            code: OVERLOADED,
            message: OVERLOADED_MESSAGE.to_string(),
            retry_after: Some(retry_after),
        }
    }

    /// The answer a runner gets when the store work of its request went
    /// over the time limit: `503` and the delay before it tries again.
    pub fn slow_store(retry_after: Duration) -> Self {
        Self::Unavailable {
            code: SLOW_STORE,
            message: SLOW_STORE_MESSAGE.to_string(),
            retry_after: Some(retry_after),
        }
    }

    /// Constructs a typed bad-request response.
    pub fn bad_request(code: &'static str, message: impl Into<String>) -> Self {
        Self::BadRequest {
            code,
            message: message.into(),
        }
    }
}

impl std::fmt::Display for ProtocolError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unauthorized => f.write_str("unauthorized"),
            Self::Forbidden => f.write_str("forbidden"),
            Self::NotFound => f.write_str("not found"),
            Self::BadRequest { code, message }
            | Self::Conflict { code, message }
            | Self::Unavailable { code, message, .. } => {
                write!(f, "{code}: {message}")
            }
            Self::Internal(message) => write!(f, "internal error: {message}"),
            Self::Store(message) => write!(f, "store error: {message}"),
        }
    }
}

impl std::error::Error for ProtocolError {}

/// A blocking-pool step that panicked or was cancelled.
impl From<tokio::task::JoinError> for ProtocolError {
    fn from(error: tokio::task::JoinError) -> Self {
        Self::Internal(error.to_string())
    }
}

impl From<OrchestrationError> for ProtocolError {
    fn from(error: OrchestrationError) -> Self {
        use OrchestrationError as E;
        let message = error.to_string();
        // One predicate owns the store classification; the credential gate
        // tells an error from a refusal by the same predicate.
        if error.is_store_error() {
            return Self::Store(message);
        }
        match error {
            // A task of another backend is indistinguishable from none.
            E::TaskNotFound(_)
            | E::WrongBackend { .. }
            | E::InputNotFound { .. }
            | E::OperatorCommandNotFound { .. } => Self::NotFound,
            E::InvalidIdentifier(_) => Self::bad_request("invalid_identifier", message),
            E::InvalidLaunchSpec(_) => Self::bad_request("invalid_launch_spec", message),
            E::TaskConflict(_) => Self::conflict("task_conflict", message),
            E::IdempotencyKeyReused { .. }
            | E::InputKeyReused { .. }
            | E::OperatorCommandKeyReused { .. } => {
                Self::conflict("idempotency_key_reused", message)
            }
            E::ResumeMessagePending { .. } => Self::conflict("comment_pending", message),
            E::StaleGeneration { .. } => Self::conflict("stale_generation", message),
            E::IllegalCommand { .. } => Self::conflict("illegal_command", message),
            E::IllegalObservation { .. } => Self::conflict("illegal_observation", message),
            E::StaleObservation { .. } => Self::conflict("stale_observation", message),
            E::SafePointNotAcknowledged { .. } => {
                Self::conflict("safe_point_not_acknowledged", message)
            }
            E::LeaseHeld { .. } => Self::conflict("lease_held", message),
            E::StaleLease { .. } => Self::conflict("stale_lease", message),
            E::LeaseExpired { .. } => Self::conflict("lease_expired", message),
            // The runner authenticated a moment before a resume superseded
            // it: from now on its credential is refused anyway.
            E::RunnerSuperseded { .. } => Self::Unauthorized,
            E::StaleRunnerSnapshot { .. } => Self::conflict("stale_snapshot", message),
            E::ObsoleteInput { .. } => Self::conflict("obsolete_input", message),
            // The verdict a person gets for an answered episode.
            E::InputAlreadyQueued { .. } | E::GateExitHeld { .. } => {
                Self::conflict("input_already_queued", message)
            }
            E::InputAlreadySettled { .. } => Self::conflict("input_already_settled", message),
            E::TaskNotAcceptingInput { .. } => Self::conflict("task_not_accepting_input", message),
            E::OperatorCommandRefused { .. } => Self::conflict("operator_command_refused", message),
            // The offer's own code and words: the guard is the offer's.
            E::EnvironmentRefreshRefused { reason, .. } => {
                Self::conflict("action_unavailable", reason)
            }
            E::OperatorCommandAlreadySettled { .. } => {
                Self::conflict("operator_command_already_settled", message)
            }
            E::NotAdmitted(_) => Self::conflict("not_admitted", message),
            E::BackendUnavailable { .. } => Self::conflict("backend_unavailable", message),
            E::TaskNotQueued { .. } => Self::conflict("task_not_queued", message),
            E::InvalidMoveAnchor { .. } => Self::bad_request("invalid_move_anchor", message),
            E::NoRoomToMove { .. } => Self::conflict("no_room_to_move", message),
            E::UnsupportedRecordVersion { .. } | E::LegacyRecordAppeared { .. } => {
                Self::Internal(message)
            }
            // Answered by the `is_store_error` check above; the arm keeps
            // the match exhaustive, so a new variant must be placed here.
            E::Persistence(_) | E::Lock { .. } => Self::Store(message),
        }
    }
}

impl From<crate::materials::MaterialError> for ProtocolError {
    fn from(error: crate::materials::MaterialError) -> Self {
        use crate::materials::MaterialError as E;
        let message = error.to_string();
        match error {
            E::NotFound => Self::NotFound,
            E::InvalidPath { .. } => Self::bad_request("invalid_material_path", message),
            E::InvalidManifest(_) => Self::bad_request("invalid_material_manifest", message),
            E::TooLarge(_) => Self::bad_request("material_too_large", message),
            E::DigestMismatch(_) => Self::bad_request("material_digest_mismatch", message),
            E::Incomplete(_) => Self::bad_request("material_incomplete", message),
            E::Refused(_) => Self::bad_request("material_refused", message),
            E::QuotaExceeded(_) => Self::conflict("material_quota_exceeded", message),
            E::IdReused(_) => Self::conflict("material_id_reused", message),
            E::TaskArchived(_) => Self::conflict("task_archived", message),
            E::Persistence(_) | E::Io { .. } | E::Internal(_) => Self::Internal(message),
        }
    }
}

impl From<crate::observers::ObserverError> for ProtocolError {
    fn from(error: crate::observers::ObserverError) -> Self {
        use crate::observers::ObserverError as E;
        let message = error.to_string();
        match error {
            E::Invalid { .. } => Self::bad_request("invalid_observer", message),
            E::Persistence(_)
            | E::Lock { .. }
            | E::UnsupportedRecordVersion { .. }
            | E::LockMismatch { .. } => Self::Internal(message),
        }
    }
}

/// Result type of the protocol service.
pub type ProtocolResult<T> = Result<T, ProtocolError>;
