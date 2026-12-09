//! The routes of `/internal/v1`, served only on the internal listener
//! (`server.internal.bind`), never on the public one.
//!
//! `GET /internal/v1/ready` answers `200` with no body and asks for no
//! credential: it tells a kubelet's readiness probe that the server is
//! serving requests, and says nothing else.

use axum::http::StatusCode;
use axum::routing::get;
use axum::Router;

/// The readiness route.
pub const READY_PATH: &str = "/internal/v1/ready";

/// The `/internal/v1` routes.
pub fn routes<S: Clone + Send + Sync + 'static>() -> Router<S> {
    Router::new().route(READY_PATH, get(|| async { StatusCode::OK }))
}
