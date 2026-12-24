//! Handlers for the daemon API and its bearer-token gate.
//!
//! The owner routes of this module start a task (`POST /tasks`) and keep the
//! default-harness setting; the control plane's own owner routes
//! (`/control/v1/…`) serve every task read, the executions included (U8).
//! Nothing here reads a task's storage: an execution is read through its
//! task, from its runner or a read-only runner (D63), whatever its backend.
//!
//! # Why the auth check is hand-rolled instead of `axum-extra`'s typed header
//!
//! `axum-extra`'s `Authorization<Bearer>` extractor is a natural fit for
//! *parsing* the header, but using it as a handler argument means a missing
//! or malformed header fails as an extractor rejection, which axum renders
//! with a short text body describing the problem. The plan requires "no
//! body content" on a refusal — the token itself must not be confirmed or
//! denied by anything the response says beyond the status code — so the
//! check is done by hand, in a `middleware::from_fn_with_state` layer that
//! only ever returns a bare status code. The layer is
//! [`narsor_engine::auth::gate::require_owner`]: the process token in trusted mode,
//! the installation owner's OIDC token in network mode (U7).

use std::path::PathBuf;
use std::sync::Arc;

use axum::extract::{Extension, State};
use axum::http::StatusCode;
use axum::middleware;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::Value;

use crate::api::ApiServices;
use crate::auth_gate as gate;
use crate::auth_gate::OwnerAuth;
use crate::catalogue::CatalogueStore;
use crate::controller_protocol::http as protocol_http;
use narsor_engine::api::dto::{
    HarnessSelectionSnapshot, RequestErrorResponse, SetHarnessSelectionRequest, StartTaskRequest,
    StartTaskResponse,
};
use narsor_engine::catalogue::{CatalogueHandle, LiveCatalogue};
use narsor_engine::controller_protocol::{ProtocolError, ProtocolService};
use narsor_engine::domain::catalog_set::{Lookup, SetItemKind};
use narsor_engine::domain::TaskId;
use narsor_engine::environment::{LaunchError, LaunchIntent, LaunchResolver};
use narsor_engine::launch::CatalogLaunchResolver;
use narsor_engine::orchestration::OwnerRef;
use narsor_engine::persistence::{
    DefaultHarnessSelector, HarnessSelectionError,
    HarnessSelectionSnapshot as PersistenceHarnessSelectionSnapshot,
};
use narsor_engine::registry::{BranchLister, GitBranchLister};
use narsor_engine::tasks::{self, TaskError};
use narsor_engine::workflows::WorkflowResolver;
use narsor_protocol::controller::CatalogueRefusal;

mod control;
pub mod internal;

#[derive(Clone)]
struct AppState {
    /// The active catalogue: every read goes through a snapshot of it.
    catalogue: Arc<dyn CatalogueHandle>,
    /// The approved versions, for the approval routes.
    catalogue_store: Option<Arc<CatalogueStore>>,
    /// `server.catalog`, only for the routes that change a repository entry.
    catalog_dir: PathBuf,
    harness_selector: Option<Arc<DefaultHarnessSelector>>,
    control: Option<Arc<narsor_engine::controller_protocol::ProtocolService>>,
    local_launch: Option<Arc<CatalogLaunchResolver>>,
    /// The shared catalog sets `/control/v1/catalog-sets` lists and updates.
    catalog_sets: Option<Arc<crate::catalog_sets::CatalogSets>>,
    /// Whether this is the trusted local daemon: only it serves the files
    /// of its own disk to its owner (U6).
    local: bool,
    /// What a client calls this connection.
    connection_name: String,
    /// Lists the branches of a registered repository's remote.
    branch_lister: Arc<dyn BranchLister>,
}

/// Builds the router of a server with one listener: [`public_router`] plus
/// the observer routes (with a control plane). It serves no `/internal/v1`
/// route.
pub fn router(auth: OwnerAuth, catalog_dir: PathBuf, services: ApiServices) -> Router {
    let control = services.control.clone();
    let mut router = public_router(auth, catalog_dir, services);
    if let Some(control) = control {
        router = router.merge(protocol_http::observer_routes(control));
    }
    router
}

/// The routes of the internal listener (`server.internal.bind`): the
/// controller, observer and runner routes (with a control plane), and
/// [`internal::routes`]. No owner or identity route is here, and the
/// listener has no trusted-proxy check: each of these routes checks its own
/// credential (a controller's signature, a runner's per-task credential,
/// the observer worker key or a run token).
pub fn internal_router(control: Option<Arc<ProtocolService>>) -> Router {
    let mut router = Router::new().merge(internal::routes());
    if let Some(control) = control {
        router = router
            .merge(protocol_http::controller_routes(Arc::clone(&control)))
            .merge(protocol_http::observer_routes(Arc::clone(&control)))
            .merge(protocol_http::runner_routes(control));
    }
    router
}

/// The routes of the local controller's own loopback listener
/// ([`super::ApiServices::local_controller_listener`]): the controller,
/// runner and observer routes (with a control plane), nothing else.
pub fn local_controller_router(control: Option<Arc<ProtocolService>>) -> Router {
    let mut router = Router::new();
    if let Some(control) = control {
        router = router
            .merge(protocol_http::controller_routes(Arc::clone(&control)))
            .merge(protocol_http::runner_routes(Arc::clone(&control)))
            .merge(protocol_http::observer_routes(control));
    }
    router
}

/// Builds the public router: `POST /tasks` and the default-harness setting behind
/// the owner gate (`auth`: the process token, or the owner's OIDC token).
/// Every execution lives on a backend's storage and is driven and read by
/// its runner; the daemon drives none and reads none.
///
/// The identity routes (`/auth/v1/…`) sit outside it: a caller who is not
/// the owner yet must be able to claim the installation.
///
/// With a control plane in `services` (U2), its owner routes
/// (`/control/v1/…`) join the gated set, while its controller
/// (`/controller/v1/…`) and runner (`/runner/v1/…`) routes are merged after
/// the gate: they authenticate with their own credentials
/// ([`crate::controller_protocol::http`]), never with the owner token. They
/// stay on the public listener when there is an internal one too, so that a
/// controller outside the cluster reaches its control plane through the
/// public URL (docs/operations/server.md, "A computer as a backend"). The
/// observer routes are not here: see [`router`] and [`internal_router`].
///
/// `catalog_dir` is the daemon's own catalogue
/// (`config::Resolved::catalog_dir`): what the routes read when `services`
/// has no catalogue handle, and what they change.
pub fn public_router(auth: OwnerAuth, catalog_dir: PathBuf, services: ApiServices) -> Router {
    let control = services.control.clone();
    let local = matches!(auth, OwnerAuth::Trusted { .. });
    let state = AppState {
        catalogue: match &services.catalogue {
            Some(store) => Arc::clone(store) as Arc<dyn CatalogueHandle>,
            None => {
                let workflows = services
                    .workflows
                    .unwrap_or_else(|| WorkflowResolver::new(&catalog_dir));
                Arc::new(LiveCatalogue::new(&catalog_dir, workflows))
            }
        },
        catalogue_store: services.catalogue,
        local,
        connection_name: services
            .connection_name
            .unwrap_or_else(|| if local { "local" } else { "remote" }.to_string()),
        catalog_dir,
        harness_selector: services.harness_selector,
        control: control.clone(),
        local_launch: services.local_launch,
        catalog_sets: services.catalog_sets,
        branch_lister: services
            .branch_lister
            .unwrap_or_else(|| Arc::new(GitBranchLister::default())),
    };
    let mut owner = Router::new()
        .route(
            "/settings/agent-harness",
            get(get_harness_selection)
                .put(put_harness_selection)
                .delete(delete_harness_selection),
        )
        .route("/tasks", post(post_start_task));
    if let Some(control) = &control {
        owner = owner
            .merge(protocol_http::owner_routes(Arc::clone(control)))
            .merge(control::routes());
    }
    // The owner gate covers everything above; controllers and runners are
    // not owners and pass their own credential gates instead (U2).
    let mut router = owner
        .layer(middleware::from_fn_with_state(
            auth.clone(),
            gate::require_owner,
        ))
        .merge(gate::auth_routes(auth))
        .merge(gate::client_config_routes(services.oidc_client));
    if let Some(control) = control {
        router = router
            .merge(protocol_http::controller_routes(Arc::clone(&control)))
            .merge(protocol_http::runner_routes(control));
    }
    router.with_state(state)
}

/// Reads the daemon's authoritative default-harness setting.
async fn get_harness_selection(
    State(state): State<AppState>,
) -> Result<Json<HarnessSelectionSnapshot>, ApiError> {
    let selector = require_harness_selector(&state)?;
    Ok(Json(harness_selection_view(selector.snapshot().await)))
}

/// Persists a new default-harness override and returns the post-commit view.
async fn put_harness_selection(
    State(state): State<AppState>,
    Json(request): Json<SetHarnessSelectionRequest>,
) -> Result<Json<HarnessSelectionSnapshot>, ApiError> {
    let selector = require_harness_selector(&state)?;
    Ok(Json(harness_selection_view(
        selector.set(request.harness).await?,
    )))
}

/// Removes the durable override and returns the configured fallback view.
async fn delete_harness_selection(
    State(state): State<AppState>,
) -> Result<Json<HarnessSelectionSnapshot>, ApiError> {
    let selector = require_harness_selector(&state)?;
    Ok(Json(harness_selection_view(selector.reset().await?)))
}

fn require_harness_selector(state: &AppState) -> Result<Arc<DefaultHarnessSelector>, ApiError> {
    state.harness_selector.clone().ok_or_else(|| {
        ApiError::Internal("default harness selector was not configured for this API server".into())
    })
}

/// An error a handler can return; every variant maps to a status code with
/// no informative body, since the only caller is the TUI/CLI client in this
/// same trust boundary and there is nothing a body would add.
enum ApiError {
    NotFound,
    /// The thing the request names does not exist, and the caller is told
    /// which: `404` with a [`RequestErrorResponse`] body.
    Missing {
        code: &'static str,
        message: String,
    },
    /// The request itself is malformed or asks for something the workflow
    /// definition does not allow (an unknown workflow reference, an illegal
    /// transition target). `400`.
    BadRequest(String),
    /// A request error safe to return to a local authenticated client.
    Request {
        code: &'static str,
        message: String,
    },
    /// A conflict the operator is told the reason of — a proposal about a
    /// moment that has passed (KTD9), a decision already undone. `409`
    /// with a [`RequestErrorResponse`] body.
    Refused {
        code: &'static str,
        message: String,
    },
    /// Something that should have answered did not: `503` with a reason.
    Unavailable {
        code: &'static str,
        message: String,
    },
    /// An approval of the catalogue that changed nothing, with every reason.
    Catalogue(StatusCode, Box<CatalogueRefusal>),
    /// Anything else that stops a handler from completing: `500`.
    Internal(String),
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        match self {
            ApiError::NotFound => StatusCode::NOT_FOUND.into_response(),
            ApiError::Missing { code, message } => (
                StatusCode::NOT_FOUND,
                Json(RequestErrorResponse {
                    code: code.to_owned(),
                    message,
                }),
            )
                .into_response(),
            ApiError::BadRequest(message) => {
                tracing::debug!(message, "api: bad request");
                StatusCode::BAD_REQUEST.into_response()
            }
            ApiError::Request { code, message } => (
                StatusCode::BAD_REQUEST,
                Json(RequestErrorResponse {
                    code: code.to_owned(),
                    message,
                }),
            )
                .into_response(),
            ApiError::Refused { code, message } => (
                StatusCode::CONFLICT,
                Json(RequestErrorResponse {
                    code: code.to_owned(),
                    message,
                }),
            )
                .into_response(),
            ApiError::Unavailable { code, message } => (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(RequestErrorResponse {
                    code: code.to_owned(),
                    message,
                }),
            )
                .into_response(),
            ApiError::Catalogue(status, refusal) => (status, Json(refusal)).into_response(),
            ApiError::Internal(message) => {
                tracing::warn!(message, "api: internal error serving request");
                StatusCode::INTERNAL_SERVER_ERROR.into_response()
            }
        }
    }
}

impl From<ProtocolError> for ApiError {
    fn from(error: ProtocolError) -> Self {
        protocol_error_as_api(error)
    }
}

impl From<HarnessSelectionError> for ApiError {
    fn from(error: HarnessSelectionError) -> Self {
        match error {
            HarnessSelectionError::UnsupportedHarness { .. } => ApiError::Request {
                code: "unsupported_harness",
                message: error.to_string(),
            },
            other => ApiError::Internal(other.to_string()),
        }
    }
}

fn harness_selection_view(
    snapshot: PersistenceHarnessSelectionSnapshot,
) -> HarnessSelectionSnapshot {
    HarnessSelectionSnapshot {
        supported: snapshot.supported,
        configured: snapshot.configured,
        override_harness: snapshot.override_harness,
        effective: snapshot.effective,
        revision: snapshot.revision,
    }
}

/// Maps a [`TaskError`] (starting a task, `POST /tasks`): a definition that
/// fails static validation is the caller's fault (`400`); everything else
/// (a rejected workspace, a failed clone, a storage error) is `500`.
impl From<TaskError> for ApiError {
    fn from(error: TaskError) -> Self {
        match error {
            TaskError::InvalidDefinition { violations } => {
                ApiError::BadRequest(violations.join("; "))
            }
            other => ApiError::Internal(other.to_string()),
        }
    }
}

fn protocol_error_as_api(error: ProtocolError) -> ApiError {
    match error {
        ProtocolError::NotFound => ApiError::NotFound,
        ProtocolError::BadRequest { code, message } => ApiError::Request { code, message },
        ProtocolError::Conflict { code, message } => ApiError::Refused { code, message },
        ProtocolError::Unavailable { code, message, .. } => ApiError::Unavailable { code, message },
        ProtocolError::Unauthorized | ProtocolError::Forbidden => ApiError::NotFound,
        ProtocolError::Internal(message) | ProtocolError::Store(message) => {
            ApiError::Internal(message)
        }
    }
}

// ---------------------------------------------------------------------------
// Mutating endpoints (U3)
// ---------------------------------------------------------------------------

/// `POST /tasks` — starts a new execution and drives it in the background.
///
/// Mirrors `narsor run`'s own two steps
/// ([`tasks::start_task`] then [`Engine::run`]), except the run itself is
/// hop-spawned rather than awaited: the plan calls for `202 Accepted` with
/// the new `execution_id` the moment the execution exists, not once it
/// finishes — a workflow can run for as long as its longest human gate.
async fn post_start_task(
    State(state): State<AppState>,
    Extension(owner): Extension<OwnerRef>,
    Json(body): Json<StartTaskRequest>,
) -> Result<(StatusCode, Json<StartTaskResponse>), ApiError> {
    let control = state.control.as_ref().ok_or_else(|| {
        ProtocolError::Internal("local task scheduler is not configured".to_string())
    })?;
    let launch = state.local_launch.as_ref().ok_or_else(|| {
        ProtocolError::Internal("local task resolver is not configured".to_string())
    })?;
    let task_id = TaskId::parse(&body.task_id).map_err(|error| ProtocolError::BadRequest {
        code: "invalid_identifier",
        message: error.to_string(),
    })?;
    let digest = narsor_engine::domain::canonical_sha256(
        &serde_json::to_value(&body).map_err(|error| ProtocolError::Internal(error.to_string()))?,
    );
    if let Some(task) = control.replay_sealed_task(&owner, &task_id, &digest)? {
        return Ok((StatusCode::ACCEPTED, Json(StartTaskResponse { task })));
    }
    // A workflow is named, never given as a path: no server opens a file
    // that a request body names. The owner's names follow the lookup rule
    // of catalog sets without a set (KTD12).
    let invalid_reference = |error: LaunchError| ProtocolError::BadRequest {
        code: error.code(),
        message: error.to_string(),
    };
    let catalogue = launch.catalogue();
    let workflow = catalogue
        .resolve_reference(SetItemKind::Workflow, &body.workflow, Lookup::Request)
        .map_err(invalid_reference)?;
    let mut workspaces = body.workspaces.clone();
    for workspace in workspaces.values_mut() {
        if let Some(repository) = &workspace.repository {
            workspace.repository = Some(
                catalogue
                    .resolve_reference(SetItemKind::Repository, repository, Lookup::Request)
                    .map_err(invalid_reference)?,
            );
        }
    }
    let resolved = catalogue
        .workflows()
        .resolve_name(&workflow)
        .map_err(|error| ProtocolError::BadRequest {
            code: "invalid_workflow",
            message: error.to_string(),
        })?;
    let definition =
        tasks::load_resolved(&resolved).map_err(|error| ProtocolError::BadRequest {
            code: "invalid_workflow",
            message: error.to_string(),
        })?;
    let inputs = Value::Object(body.inputs.clone());
    let label_refusal = |error: narsor_engine::domain::LabelError| ProtocolError::BadRequest {
        code: "invalid_task_label",
        message: error.to_string(),
    };
    let ticket = narsor_engine::domain::normalize_label(
        "ticket",
        body.ticket.as_deref(),
        narsor_engine::domain::TICKET_MAX_CHARS,
    )
    .map_err(label_refusal)?;
    let title = narsor_engine::domain::normalize_label(
        "title",
        body.title.as_deref(),
        narsor_engine::domain::TITLE_MAX_CHARS,
    )
    .map_err(label_refusal)?;
    let sealed = launch
        .resolve_definition(
            &catalogue,
            &LaunchIntent {
                workflow_id: definition.id.clone(),
                workflow_version: definition.version,
                inputs,
                workspaces,
                ticket,
                title,
                ..LaunchIntent::default()
            },
            definition,
        )
        .map_err(|error| ProtocolError::BadRequest {
            code: error.code(),
            message: error.to_string(),
        })?;
    let task = control.create_sealed_task(&owner, task_id, digest, sealed)?;

    Ok((StatusCode::ACCEPTED, Json(StartTaskResponse { task })))
}
