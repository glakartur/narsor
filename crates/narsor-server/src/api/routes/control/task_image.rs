//! `GET` and `PUT /control/v1/task-image`: the published task image record
//! and where a new build must go (KTD1, KTD2, KTD10). Behind the owner
//! gate, like every route of `/control/v1`.

use std::sync::Arc;

use axum::extract::rejection::JsonRejection;
use axum::extract::State;
use axum::Json;

use super::super::{ApiError, AppState};
use super::blocking;
use narsor_engine::controller_protocol::{ProtocolError, ProtocolService};
use narsor_engine::domain::display::{without_unsafe_chars, without_unsafe_chars_multiline};
use narsor_protocol::controller::{PublishTaskImageRequest, PublishedTaskImage, TaskImageStatus};

/// The control plane, or `503` on a server without one.
fn control(state: &AppState) -> Result<Arc<ProtocolService>, ApiError> {
    state.control.clone().ok_or_else(|| ApiError::Unavailable {
        code: "task_image_unavailable",
        message: "this server has no control plane, so it keeps no task image".to_string(),
    })
}

/// `GET /control/v1/task-image` — the published record (none before the
/// first publication) and the capability of the instance's controller.
pub(super) async fn get_task_image(
    State(state): State<AppState>,
) -> Result<Json<TaskImageStatus>, ApiError> {
    let control = control(&state)?;
    Ok(Json(blocking(move || control.task_image_status()).await??))
}

/// `PUT /control/v1/task-image` — publishes a record. A body with an
/// unknown field is a `400`; an invalid record is a `400` with
/// `task_image_invalid`; a record built against another generation than the
/// stored one is a `409` with `task_image_generation_conflict`. The
/// accepted record, with its generation, is the answer.
pub(super) async fn put_task_image(
    State(state): State<AppState>,
    payload: Result<Json<PublishTaskImageRequest>, JsonRejection>,
) -> Result<Json<PublishedTaskImage>, ApiError> {
    let control = control(&state)?;
    let Json(request) = payload.map_err(|rejection| ApiError::Request {
        code: "invalid_request",
        message: without_unsafe_chars(&rejection.body_text()),
    })?;
    let published = blocking(move || control.publish_task_image(request))
        .await?
        .map_err(|error| match error {
            // The problems quote the record, which a client wrote.
            ProtocolError::BadRequest { code, message } => ProtocolError::BadRequest {
                code,
                message: without_unsafe_chars_multiline(&message),
            },
            other => other,
        })?;
    Ok(Json(published))
}
