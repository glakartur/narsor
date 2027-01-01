//! The routes of the approved catalogue: its status, the files of a version,
//! the approval of a new one, and the return to the previous one. Behind the
//! owner gate, like every route of `/control/v1`, and on the public listener
//! only: no controller, runner or automation reaches them.
//!
//! Every refusal comes before anything of the active version changes, and
//! names its reasons ([`CatalogueRefusal`]).

use std::collections::BTreeMap;
use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::rejection::BytesRejection;
use axum::extract::{DefaultBodyLimit, Path, State};
use axum::http::{header, StatusCode};
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::{Json, Router};
use narsor_catalog::manifest::content_digest;
use narsor_engine::controller_protocol::{ProtocolError, ProtocolService};
use narsor_engine::domain::display::{without_unsafe_chars, without_unsafe_chars_multiline};
use narsor_protocol::controller::{
    CatalogueCommitRequest, CatalogueCommitResponse, CatalogueContent, CatalogueFileBytes,
    CatalogueRefusal, CatalogueRestoreRequest, CatalogueStatusResponse, RuntimeKind,
    TaskImageStatus, CATALOGUE_INVALID_CODE, CATALOGUE_NOT_CURRENT_CODE,
    CATALOGUE_NO_PREVIOUS_CODE, MAX_CATALOGUE_BYTES, MAX_CATALOGUE_COMMIT_BODY,
};
use serde::de::DeserializeOwned;

use super::super::{ApiError, AppState};
use super::blocking;
use crate::catalogue::{CatalogueError, CatalogueStatus, CatalogueStore, VerifiedCatalogue};

pub(super) fn routes() -> Router<AppState> {
    Router::new()
        .route("/control/v1/catalogue", get(get_status))
        .route(
            "/control/v1/catalogue/versions",
            post(post_version).layer(DefaultBodyLimit::max(MAX_CATALOGUE_COMMIT_BODY)),
        )
        .route("/control/v1/catalogue/versions/{number}", get(get_version))
        .route("/control/v1/catalogue/restore", post(post_restore))
}

/// The version store and the control plane that follows it, or `503` on a
/// server without them.
fn services(state: &AppState) -> Result<(Arc<CatalogueStore>, Arc<ProtocolService>), ApiError> {
    state
        .catalogue_store
        .clone()
        .zip(state.control.clone())
        .ok_or_else(|| ApiError::Unavailable {
            code: "catalogue_unavailable",
            message: "this server keeps no approved catalogue".to_string(),
        })
}

/// `GET /control/v1/catalogue`.
async fn get_status(
    State(state): State<AppState>,
) -> Result<Json<CatalogueStatusResponse>, ApiError> {
    let (store, control) = services(&state)?;
    let status = blocking(move || {
        // The target is the same for both runtimes.
        let TaskImageStatus {
            target,
            docker_answers,
            ..
        } = control.task_image_status(RuntimeKind::Runner)?;
        let CatalogueStatus { history, active } = store.status();
        let version = active.as_ref().and_then(|active| active.version());
        Ok::<_, ProtocolError>(CatalogueStatusResponse {
            instance_id: store.instance_id().clone(),
            history,
            active: version.map(|version| version.manifest().clone()),
            target,
            docker_answers,
        })
    })
    .await??;
    Ok(Json(status))
}

/// `GET /control/v1/catalogue/versions/{number}` — the active or the previous
/// version with its files; `404` for any other.
async fn get_version(
    State(state): State<AppState>,
    Path(number): Path<u64>,
) -> Result<impl IntoResponse, ApiError> {
    let (store, _) = services(&state)?;
    let version = blocking(move || {
        let version = store.read_version(number).map_err(refused)?;
        let version = version.ok_or_else(|| ApiError::Missing {
            code: "catalogue_version_not_kept",
            message: format!("the server does not keep the files of version {number}"),
        })?;
        serde_json::to_vec(&version).map_err(|error| ApiError::Internal(error.to_string()))
    })
    .await??;
    Ok(([(header::CONTENT_TYPE, "application/json")], version))
}

/// `POST /control/v1/catalogue/versions` — a [`CatalogueCommitRequest`].
async fn post_version(
    State(state): State<AppState>,
    body: Result<Bytes, BytesRejection>,
) -> Result<Json<CatalogueCommitResponse>, ApiError> {
    let (store, control) = services(&state)?;
    let body = received(body)?;
    // Decoding and hashing the files take a while too.
    let committed = blocking(move || commit(&store, &control, body)).await??;
    Ok(Json(committed))
}

fn commit(
    store: &CatalogueStore,
    control: &ProtocolService,
    body: Bytes,
) -> Result<CatalogueCommitResponse, ApiError> {
    let CatalogueCommitRequest {
        expected,
        content,
        files,
    } = parsed(&body)?;
    drop(body);
    let size: u64 = files.values().map(|file| file.0.len() as u64).sum();
    if size > MAX_CATALOGUE_BYTES {
        return Err(too_large());
    }
    let expected = expected.as_ref();
    let repeated = store
        .check_base(expected, &content_digest(&content))
        .map_err(refused)?;
    let committed = match repeated {
        Some(committed) => committed,
        None => {
            let verified = verified(store, content, files).map_err(refused)?;
            store.commit(expected, verified).map_err(refused)?
        }
    };
    Ok(announced(control, committed))
}

/// The files of a commit, staged and checked. The problems of all paths come
/// together.
fn verified(
    store: &CatalogueStore,
    content: CatalogueContent,
    files: BTreeMap<String, CatalogueFileBytes>,
) -> Result<VerifiedCatalogue, CatalogueError> {
    let staged = store.stage()?;
    let mut problems = Vec::new();
    for (path, CatalogueFileBytes(bytes)) in files {
        let listed = content.files.get(&path);
        match staged.add_file(&path, &bytes, listed.is_some_and(|file| file.executable)) {
            Ok(()) => {}
            Err(CatalogueError::Invalid(found)) => problems.extend(found),
            Err(error) => return Err(error),
        }
    }
    if problems.is_empty() {
        staged.verify(content)
    } else {
        Err(CatalogueError::Invalid(problems))
    }
}

/// `POST /control/v1/catalogue/restore` — a [`CatalogueRestoreRequest`].
async fn post_restore(
    State(state): State<AppState>,
    body: Result<Bytes, BytesRejection>,
) -> Result<Json<CatalogueCommitResponse>, ApiError> {
    let (store, control) = services(&state)?;
    let CatalogueRestoreRequest { expected } = parsed(&received(body)?)?;
    let committed = blocking(move || {
        let committed = store.restore_previous(&expected).map_err(refused)?;
        Ok::<_, ApiError>(announced(&control, committed))
    })
    .await??;
    Ok(Json(committed))
}

/// Lets what waits for the catalogue look at the active version: tasks that
/// wait for an image, claims of the automation worker, and the watchers of
/// the task egress allowlist (the sets bring entries). A repeated request
/// does it again, because the first one may have ended before it did.
fn announced(
    control: &ProtocolService,
    committed: CatalogueCommitResponse,
) -> CatalogueCommitResponse {
    control.reschedule();
    control.wake_observer_claims();
    control.notify_task_egress_change();
    committed
}

fn received(body: Result<Bytes, BytesRejection>) -> Result<Bytes, ApiError> {
    body.map_err(|rejection| {
        if rejection.status() == StatusCode::PAYLOAD_TOO_LARGE {
            too_large()
        } else {
            invalid_request(&rejection.body_text())
        }
    })
}

fn parsed<T: DeserializeOwned>(body: &[u8]) -> Result<T, ApiError> {
    serde_json::from_slice(body).map_err(|error| invalid_request(&error.to_string()))
}

fn invalid_request(reason: &str) -> ApiError {
    ApiError::Request {
        code: "invalid_request",
        message: without_unsafe_chars(reason),
    }
}

fn too_large() -> ApiError {
    ApiError::Catalogue(
        StatusCode::PAYLOAD_TOO_LARGE,
        Box::new(CatalogueRefusal::too_large()),
    )
}

/// The answer to a request that the store refused.
fn refused(error: CatalogueError) -> ApiError {
    // The message quotes names and texts of the files.
    let message = without_unsafe_chars_multiline(&error.to_string());
    let (status, code, active, problems) = match error {
        CatalogueError::NotCurrent { active } => (
            StatusCode::CONFLICT,
            CATALOGUE_NOT_CURRENT_CODE,
            active,
            Vec::new(),
        ),
        CatalogueError::NoPrevious => (
            StatusCode::CONFLICT,
            CATALOGUE_NO_PREVIOUS_CODE,
            None,
            Vec::new(),
        ),
        CatalogueError::Invalid(problems) => (
            StatusCode::BAD_REQUEST,
            CATALOGUE_INVALID_CODE,
            None,
            problems.into_iter().map(Into::into).collect(),
        ),
        CatalogueError::Store(error) => return ApiError::Internal(error.to_string()),
    };
    ApiError::Catalogue(
        status,
        Box::new(CatalogueRefusal {
            code: code.to_string(),
            message,
            active,
            problems,
        }),
    )
}
