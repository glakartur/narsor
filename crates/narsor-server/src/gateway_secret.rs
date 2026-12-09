//! The per-instance gateway secret (`server.gateway_secret_file`) that the
//! internal status routes require as `Authorization: Bearer <secret>`.
//!
//! The file is read on every request, so a rotated Secret takes effect
//! without a restart (the same rule as the controller's token file).

use std::path::PathBuf;
use std::sync::Arc;

use axum::extract::{Request, State};
use axum::http::{header, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use narsor_engine::controller_protocol::credentials::constant_time_eq;

/// Where the gateway secret is read from. `Debug` shows only the path.
#[derive(Debug, Clone)]
pub struct GatewaySecret {
    file: Option<PathBuf>,
}

impl GatewaySecret {
    /// The secret in `file`; `None` means the guarded routes do not exist.
    pub fn new(file: Option<PathBuf>) -> Self {
        Self { file }
    }
}

/// Lets a request through only with the gateway secret: `404` when none is
/// configured, `503` when its file is unreadable or empty, `401` for a
/// missing or wrong bearer.
pub async fn require_gateway_secret(
    State(secret): State<Arc<GatewaySecret>>,
    request: Request,
    next: Next,
) -> Response {
    let Some(file) = &secret.file else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let expected = match tokio::fs::read_to_string(file).await {
        Ok(text) if !text.trim().is_empty() => text.trim().to_string(),
        Ok(_) => {
            tracing::warn!(file = %file.display(), "internal status: the gateway secret file is empty");
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        }
        Err(error) => {
            tracing::warn!(file = %file.display(), %error, "internal status: cannot read the gateway secret");
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        }
    };
    let presented = request
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "));
    match presented {
        Some(presented) if constant_time_eq(presented.as_bytes(), expected.as_bytes()) => {
            next.run(request).await
        }
        _ => StatusCode::UNAUTHORIZED.into_response(),
    }
}
