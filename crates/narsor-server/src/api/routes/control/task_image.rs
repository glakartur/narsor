//! `GET` of the image of each runtime in the active catalogue
//! ([`RuntimeKind::control_route`]) and where a new build must go (KTD1,
//! KTD2, KTD10). An image changes only with a catalogue version. Behind the owner gate, like every route of `/control/v1`.

use std::sync::Arc;

use axum::extract::State;
use axum::routing::{get, MethodRouter};
use axum::Json;

use super::super::{ApiError, AppState};
use super::blocking;
use narsor_engine::controller_protocol::ProtocolService;
use narsor_protocol::controller::{RuntimeKind, TaskImageStatus};

/// The control plane, or `503` on a server without one.
fn control(state: &AppState) -> Result<Arc<ProtocolService>, ApiError> {
    state.control.clone().ok_or_else(|| ApiError::Unavailable {
        code: "task_image_unavailable",
        message: "this server has no control plane, so it keeps no task image".to_string(),
    })
}

/// The routes of the record of `kind`.
pub(super) fn routes(kind: RuntimeKind) -> MethodRouter<AppState> {
    get(move |state| get_task_image(kind, state))
}

/// `GET` — the image record of `kind` (none when the active catalogue has no
/// image for it) and the capability of the instance's controller.
async fn get_task_image(
    kind: RuntimeKind,
    State(state): State<AppState>,
) -> Result<Json<TaskImageStatus>, ApiError> {
    let control = control(&state)?;
    let status = blocking(move || control.task_image_status(kind)).await??;
    Ok(Json(status))
}
