//! Enrollment codes and enrolling a controller with one.

use chrono::{DateTime, Utc};

use crate::controller_protocol::credentials::RegisteredCode;
use crate::controller_protocol::error::{ProtocolError, ProtocolResult};
use crate::controller_protocol::service::lease::bounded_ttl;
use crate::controller_protocol::service::{parse_identifier, ProtocolService};
use crate::controller_protocol::wire::*;
use crate::domain::BackendId;
use crate::environment::BackendKind;

impl ProtocolService {
    /// Creates a one-time code enrolling one controller for `backend_id`.
    pub fn create_enrollment(
        &self,
        backend_id: &str,
        request: CreateEnrollmentRequest,
    ) -> ProtocolResult<EnrollmentResponse> {
        let id = parse_identifier(BackendId::parse(backend_id))?;
        let record = self
            .launch
            .backend_record(&id)
            .map_err(|error| ProtocolError::bad_request(error.code(), error.to_string()))?
            .ok_or(ProtocolError::NotFound)?;
        // Judged by what the backend is, not by its id: the daemon's own
        // `local` asked for over HTTP is one more such backend (R15). Its
        // trust scope does not count either: a `local` backend declared with
        // another one after the server started runs tasks the same way.
        if record.kind == BackendKind::Local && !request.accept_workstation_risk {
            return Err(ProtocolError::bad_request(
                WORKSTATION_RISK_NOT_ACCEPTED,
                WORKSTATION_RISK,
            ));
        }
        self.issue_enrollment(backend_id, request)
    }

    /// A one-time code, valid for `ttl`, for the controller a trusted
    /// daemon starts for its built-in `local` backend. Not reachable over
    /// HTTP: the daemon calls it in process, for a controller it starts
    /// itself (KTD11), on every start (KTD7).
    pub fn create_builtin_local_enrollment(
        &self,
        ttl: std::time::Duration,
    ) -> ProtocolResult<EnrollmentResponse> {
        let backend_id = BackendId::parse(crate::environment::BackendRecord::LOCAL_ID)
            .expect("a valid backend id");
        let ttl = bounded_ttl(
            Some(ttl.as_secs()),
            self.config.default_enrollment_ttl,
            self.config.max_enrollment_ttl,
        );
        // Every start of the daemon makes one: the earlier ones that
        // expired unused go with it.
        let (record, code) = self
            .credentials
            .create_enrollment_replacing_expired(&backend_id, ttl)?;
        Ok(EnrollmentResponse {
            enrollment_code: code.expose().to_string(),
            backend_id: record.backend_id.to_string(),
            expires_at: record.expires_at,
        })
    }

    /// Whether `backend` has any controller identity, revoked or not.
    pub fn backend_has_controller(&self, backend: &BackendId) -> ProtocolResult<bool> {
        Ok(self
            .credentials
            .controllers()?
            .iter()
            .any(|record| record.backend_id == *backend))
    }

    /// Registers the pre-shared bootstrap code of `backend_id` (the setting
    /// `server.bootstrap_enrollment`), as the server does on every start.
    ///
    /// The code is ignored once the backend has any controller identity,
    /// even a revoked one: a code still mounted after a revocation must
    /// not enroll a new identity. The code reaches the controller through
    /// a Secret, not through a person, so it gets the longest lifetime an
    /// enrollment code may have ([`super::super::ProtocolConfig::max_enrollment_ttl`]);
    /// each start re-arms it until it is redeemed.
    pub fn register_bootstrap_enrollment(
        &self,
        backend_id: &str,
        name: Option<String>,
        code: &str,
    ) -> ProtocolResult<BootstrapOutcome> {
        let backend = match BackendId::parse(backend_id) {
            Ok(id) if id.as_str() != crate::environment::BackendRecord::LOCAL_ID => id,
            _ => {
                return Err(ProtocolError::bad_request(
                    "invalid_bootstrap_backend",
                    "bootstrap enrollment needs a valid backend id other than `local`",
                ))
            }
        };
        if self.backend_has_controller(&backend)? {
            return Ok(BootstrapOutcome::ControllerExists);
        }
        let record = self
            .launch
            .backend_record(&backend)
            .map_err(|error| ProtocolError::bad_request(error.code(), error.to_string()))?;
        if record.is_none() {
            return Ok(BootstrapOutcome::BackendMissing);
        }
        match self.credentials.register_enrollment_code(
            &backend,
            name,
            code,
            self.config.max_enrollment_ttl,
        )? {
            RegisteredCode::Registered(record) => Ok(BootstrapOutcome::Registered {
                expires_at: record.expires_at,
            }),
            RegisteredCode::AlreadyRedeemed => Ok(BootstrapOutcome::AlreadyRedeemed),
            RegisteredCode::Malformed => Err(ProtocolError::bad_request(
                "invalid_bootstrap_code",
                "the bootstrap code is not an enrollment code (nse.<id>.<secret>)",
            )),
        }
    }

    fn issue_enrollment(
        &self,
        backend_id: &str,
        request: CreateEnrollmentRequest,
    ) -> ProtocolResult<EnrollmentResponse> {
        let backend_id = parse_identifier(BackendId::parse(backend_id))?;
        let ttl = bounded_ttl(
            request.ttl_secs,
            self.config.default_enrollment_ttl,
            self.config.max_enrollment_ttl,
        );
        let (record, code) = self
            .credentials
            .create_enrollment(&backend_id, request.name, ttl)?;
        Ok(EnrollmentResponse {
            enrollment_code: code.expose().to_string(),
            backend_id: record.backend_id.to_string(),
            expires_at: record.expires_at,
        })
    }

    /// Redeems an enrollment code into a controller identity bound to the
    /// request's public key.
    pub fn enroll(&self, request: EnrollRequest) -> ProtocolResult<EnrollResponse> {
        let record = self
            .credentials
            .redeem_enrollment(
                &request.enrollment_code,
                &request.public_key,
                &request.proof,
            )?
            .ok_or(ProtocolError::Unauthorized)?;
        Ok(EnrollResponse {
            controller_id: record.controller_id,
            backend_id: record.backend_id,
            protocol_version: PROTOCOL_VERSION,
        })
    }
}

/// What [`ProtocolService::register_bootstrap_enrollment`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BootstrapOutcome {
    /// The code is registered and waits for its controller.
    Registered {
        /// When it stops working unless a restart re-arms it.
        expires_at: DateTime<Utc>,
    },
    /// The backend already has a controller identity; the code is ignored.
    ControllerExists,
    /// The code was already redeemed.
    AlreadyRedeemed,
    /// No backend with that id is declared.
    BackendMissing,
}
