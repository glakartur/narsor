//! The owner's secrets over HTTP: `PUT` and
//! `DELETE /control/v1/secrets/{runtime}/{name}` and
//! `GET /control/v1/secrets`, behind the owner gate; and the controller's
//! `POST /controller/v1/secret-requests/claim` and
//! `POST /controller/v1/secret-requests/{id}/result`, behind the controller
//! gate.
//!
//! A value comes only in the body of the `PUT`. The handler reads the body
//! itself and answers any body it cannot take with a fixed text: a parse
//! error of serde may quote the input.

use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::rejection::BytesRejection;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use narsor_engine::api::RequestErrorResponse;
use narsor_engine::controller_protocol::credentials::ControllerIdentity;
use narsor_engine::controller_protocol::error::ProtocolError;
use narsor_engine::controller_protocol::service::{ProtocolService, SecretRequestError};
use narsor_engine::orchestration::OwnerRef;
use narsor_protocol::controller::{
    ClaimSecretRequestsResponse, SecretChangeView, SecretOutcome, SecretRefusedResponse,
    SecretRuntime, SecretsView, SetSecretRequest, INVALID_SECRET_REQUEST, MAX_SECRET_VALUE_BYTES,
    SECRET_REFUSED, SECRET_REQUEST_TIMED_OUT, SECRET_STORE_FAILED,
};

use super::http::{blocking, HttpProtocolError, ProtocolResult};

type Service = Arc<ProtocolService>;

/// A secret request that did not complete, as an HTTP response.
pub(super) struct SecretHttpError(SecretRequestError);

impl From<SecretRequestError> for SecretHttpError {
    fn from(error: SecretRequestError) -> Self {
        Self(error)
    }
}

impl From<ProtocolError> for SecretHttpError {
    fn from(error: ProtocolError) -> Self {
        Self(SecretRequestError::Protocol(error))
    }
}

impl IntoResponse for SecretHttpError {
    fn into_response(self) -> Response {
        let error = |status, code: &str, message: String| {
            (
                status,
                Json(RequestErrorResponse {
                    code: code.to_string(),
                    message,
                }),
            )
                .into_response()
        };
        match self.0 {
            SecretRequestError::Protocol(error) => HttpProtocolError(error).into_response(),
            SecretRequestError::Refused { reason, kubectl } => (
                StatusCode::CONFLICT,
                Json(SecretRefusedResponse {
                    code: SECRET_REFUSED.to_string(),
                    message: format!("{}; nothing changed", reason.explanation()),
                    reason,
                    kubectl,
                }),
            )
                .into_response(),
            SecretRequestError::Failed { message } => {
                error(StatusCode::BAD_GATEWAY, SECRET_STORE_FAILED, message)
            }
            SecretRequestError::TimedOut { claimed } => error(
                StatusCode::GATEWAY_TIMEOUT,
                SECRET_REQUEST_TIMED_OUT,
                SecretRequestError::timeout_message(claimed).to_string(),
            ),
        }
    }
}

pub(super) type SecretResult<T> = Result<T, SecretHttpError>;

fn invalid(message: impl Into<String>) -> SecretHttpError {
    ProtocolError::bad_request(INVALID_SECRET_REQUEST, message).into()
}

fn runtime_of(word: &str) -> SecretResult<SecretRuntime> {
    SecretRuntime::parse(word)
        .ok_or_else(|| invalid("the runtime of a secret is 'runner' or 'automation'"))
}

/// `PUT /control/v1/secrets/{runtime}/{name}`: stores the value of the body;
/// answers once the store has it.
pub(super) async fn put_secret(
    State(service): State<Service>,
    Extension(_owner): Extension<OwnerRef>,
    Path((runtime, name)): Path<(String, String)>,
    body: Result<Bytes, BytesRejection>,
) -> SecretResult<Json<SecretChangeView>> {
    let runtime = runtime_of(&runtime)?;
    let body = body.map_err(|_| invalid("the body of a secret could not be read"))?;
    let request: SetSecretRequest = serde_json::from_slice(&body)
        .map_err(|_| invalid("the body must be a JSON object with one text field, `value`"))?;
    if request.value.expose().len() > MAX_SECRET_VALUE_BYTES {
        return Err(invalid(format!(
            "the value is longer than {} KiB; nothing was stored",
            MAX_SECRET_VALUE_BYTES / 1024
        )));
    }
    Ok(Json(
        service.set_secret(runtime, &name, request.value).await?,
    ))
}

/// `DELETE /control/v1/secrets/{runtime}/{name}`: removes the value; a name
/// with no value is not an error.
pub(super) async fn delete_secret(
    State(service): State<Service>,
    Extension(_owner): Extension<OwnerRef>,
    Path((runtime, name)): Path<(String, String)>,
) -> SecretResult<Json<SecretChangeView>> {
    let runtime = runtime_of(&runtime)?;
    Ok(Json(service.remove_secret(runtime, &name).await?))
}

/// `GET /control/v1/secrets`: the names that the stores hold.
pub(super) async fn get_secrets(
    State(service): State<Service>,
    Extension(_owner): Extension<OwnerRef>,
) -> SecretResult<Json<SecretsView>> {
    Ok(Json(service.list_secrets().await?))
}

/// `POST /controller/v1/secret-requests/claim`.
pub(super) async fn post_claim_secret_requests(
    State(service): State<Service>,
    Extension(identity): Extension<ControllerIdentity>,
) -> ProtocolResult<Json<ClaimSecretRequestsResponse>> {
    Ok(Json(
        blocking(&service, move |s| s.claim_secret_requests(&identity)).await?,
    ))
}

/// `POST /controller/v1/secret-requests/{id}/result`.
pub(super) async fn post_secret_result(
    State(service): State<Service>,
    Extension(identity): Extension<ControllerIdentity>,
    Path(id): Path<String>,
    Json(outcome): Json<SecretOutcome>,
) -> ProtocolResult<StatusCode> {
    service
        .finish_secret_request(&identity, &id, outcome)
        .map_err(HttpProtocolError)?;
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
#[path = "secrets_http_tests.rs"]
mod tests;
