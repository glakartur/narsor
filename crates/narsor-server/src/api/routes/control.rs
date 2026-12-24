//! The owner routes of `/control/v1` that read the daemon's own disk (U6):
//! the workflow catalogue, workflow validation, the repository registry,
//! the approved catalogue versions, the shared catalog sets, the published
//! task image, and the capabilities
//! a client checks before it offers any of it.
//!
//! They sit beside [`crate::controller_protocol::http::owner_routes`], behind
//! the same owner gate, and exist only where the control plane does. What
//! reads files of the server (a workflow *path*, a local repository) is
//! served to the trusted local daemon alone: a network-mode server answers
//! that it does not, and says so in its capabilities, so a client never
//! has to find out by failing.
//!
//! Text that comes from files or from runners and that a client only
//! displays is cleaned of control and invisible format characters
//! ([`without_unsafe_chars`]); nothing here returns a path of the server.

use std::sync::Arc;

use axum::extract::rejection::JsonRejection;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{delete, get, post};
use axum::{Json, Router};

use super::{ApiError, AppState};
use crate::catalog_sets::{CatalogSets, ForgetHostKeyError, UpdateRefusal};
use narsor_engine::controller_protocol::{
    CapabilitiesView, CreateRepositoryRequest, ProtocolError, RepositoryBranchesResponse,
    RepositoryListResponse, RepositoryView, ValidateWorkflowRequest, ValidateWorkflowResponse,
    WorkflowInputType, WorkflowInputView, WorkflowListResponse, WorkflowSource,
    WorkflowSourceRequest, WorkflowSourceResponse, WorkflowView, WorkflowWorkspaceView,
};
use narsor_engine::domain::display::{
    without_unsafe_chars, without_unsafe_chars_json, without_unsafe_chars_multiline,
};
use narsor_engine::domain::{ParamType, WorkflowDefinition};
use narsor_engine::registry::{
    BranchListError, ListingAccess, RegistryError, RepositoryEntry, RepositoryRegistry,
};
use narsor_engine::tasks::{self, TaskError};
use narsor_engine::workflows::{WorkflowEntry, WorkflowOrigin, WorkflowResolver};
use narsor_protocol::controller::{
    CatalogSetForgetHostKeyRequest, CatalogSetForgetHostKeyResponse, CatalogSetListResponse,
    CatalogSetUpdateRequest, RuntimeKind,
};

/// The largest workflow source validation parses. A definition is a few
/// kilobytes; anything near this is not one.
const MAX_WORKFLOW_SOURCE_BYTES: usize = 1024 * 1024;

/// Why a network-mode server does not return catalogue source.
const WORKFLOW_SOURCE_REASON: &str =
    "this server is not a trusted local daemon: it does not return the source of its catalogue workflows";

pub(super) fn routes() -> Router<AppState> {
    Router::new()
        .route("/control/v1/capabilities", get(get_capabilities))
        .route("/control/v1/workflows", get(get_workflows))
        .route("/control/v1/workflows/source", post(post_workflow_source))
        .route(
            "/control/v1/workflows/validate",
            post(post_validate_workflow),
        )
        .route(
            "/control/v1/repositories",
            get(get_repositories).post(post_repository),
        )
        .route("/control/v1/repositories/{id}", delete(delete_repository))
        .route(
            "/control/v1/repositories/{id}/branches",
            get(get_repository_branches),
        )
        .route("/control/v1/catalog-sets", get(get_catalog_sets))
        .route(
            "/control/v1/catalog-sets/update",
            post(post_catalog_sets_update),
        )
        .route(
            "/control/v1/catalog-sets/check",
            post(post_catalog_sets_check),
        )
        .route(
            "/control/v1/catalog-sets/forget-host-key",
            post(post_catalog_sets_forget_host_key),
        )
        .route(
            RuntimeKind::Runner.control_route(),
            task_image::routes(RuntimeKind::Runner),
        )
        .route(
            RuntimeKind::Automation.control_route(),
            task_image::routes(RuntimeKind::Automation),
        )
        .merge(catalogue::routes())
}

/// Runs blocking file work off the async threads.
async fn blocking<T, F>(work: F) -> Result<T, ProtocolError>
where
    T: Send + 'static,
    F: FnOnce() -> T + Send + 'static,
{
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|error| ProtocolError::Internal(error.to_string()))
}

// ---------------------------------------------------------------------------
// Capabilities
// ---------------------------------------------------------------------------

/// `GET /control/v1/capabilities`.
async fn get_capabilities(
    State(state): State<AppState>,
) -> Result<Json<CapabilitiesView>, ApiError> {
    Ok(Json(CapabilitiesView {
        connection_name: without_unsafe_chars(&state.connection_name),
        local_repository_paths: state.local,
    }))
}

// ---------------------------------------------------------------------------
// Workflows
// ---------------------------------------------------------------------------

/// `GET /control/v1/workflows` — built-in and catalogue workflows.
async fn get_workflows(
    State(state): State<AppState>,
) -> Result<Json<WorkflowListResponse>, ApiError> {
    let catalogue = state.catalogue.snapshot();
    let workflows = blocking(move || {
        let resolver = catalogue.workflows();
        resolver
            .list()
            .into_iter()
            .map(|entry| workflow_view(resolver, entry))
            .collect()
    })
    .await?;
    Ok(Json(WorkflowListResponse { workflows }))
}

/// Returns source only for an explicit show/eject request, never for every
/// row in the workflow catalogue.
async fn post_workflow_source(
    State(state): State<AppState>,
    Json(request): Json<WorkflowSourceRequest>,
) -> Result<Json<WorkflowSourceResponse>, ApiError> {
    let catalogue = state.catalogue.snapshot();
    let local = state.local;
    Ok(blocking(move || {
        if request.builtin {
            let name = narsor_engine::workflows::workflow_name(&request.name);
            let builtin = narsor_engine::workflows::builtin(name).ok_or(ProtocolError::NotFound)?;
            return Ok(Json(WorkflowSourceResponse {
                name: builtin.name.to_string(),
                origin_label: "built-in".to_string(),
                content: builtin.source.to_string(),
            }));
        }
        if !local {
            return Err(ProtocolError::bad_request(
                "workflow_source_unavailable",
                WORKFLOW_SOURCE_REASON,
            ));
        }
        let resolved = catalogue
            .workflows()
            .resolve_name(&request.name)
            .map_err(|_| ProtocolError::NotFound)?;
        Ok(Json(WorkflowSourceResponse {
            name: resolved.name,
            origin_label: resolved.origin.label().to_string(),
            content: resolved.source,
        }))
    })
    .await??)
}

/// One catalogue entry with what a form needs of its definition. A
/// definition that does not load stays listed, with its violations, so the
/// operator sees *why* it cannot be chosen.
fn workflow_view(resolver: &WorkflowResolver, entry: WorkflowEntry) -> WorkflowView {
    let resolved = resolver.resolve_name(&entry.name);
    let loaded = resolved
        .as_ref()
        .map_err(|_| vec!["the workflow could not be read".to_string()])
        .and_then(|resolved| tasks::load_resolved(resolved).map_err(violations_of));
    let (version, state_count, initial_state, inputs, workspaces, violations) = match loaded {
        Ok(definition) => (
            Some(definition.version),
            definition.states.len(),
            Some(definition.initial_state.clone()),
            inputs_of(&definition),
            workspaces_of(&definition),
            Vec::new(),
        ),
        Err(violations) => (None, 0, None, Vec::new(), Vec::new(), violations),
    };
    let overrides = entry.is_override();
    let origin_label = entry.origin.label().to_string();
    let set = entry.origin.set_prefix().map(str::to_string);
    let shadow_labels = entry
        .shadows
        .iter()
        .map(|origin| origin.label().to_string())
        .collect();
    WorkflowView {
        name: without_unsafe_chars(&entry.name),
        source: match entry.origin {
            WorkflowOrigin::BuiltIn => WorkflowSource::BuiltIn,
            WorkflowOrigin::User(_) => WorkflowSource::User,
            WorkflowOrigin::Root(_) | WorkflowOrigin::File(_) | WorkflowOrigin::Set { .. } => {
                WorkflowSource::Catalog
            }
        },
        description: entry
            .description
            .map(|description| without_unsafe_chars(&description)),
        valid: violations.is_empty(),
        overrides,
        version,
        state_count,
        initial_state,
        inputs,
        workspaces,
        violations,
        origin_label,
        shadow_labels,
        has_builtin: Some(narsor_engine::workflows::builtin(&entry.name).is_some()),
        set,
    }
}

/// The declared inputs, cleaned for display.
fn inputs_of(definition: &WorkflowDefinition) -> Vec<WorkflowInputView> {
    definition
        .inputs
        .iter()
        .map(|input| WorkflowInputView {
            name: without_unsafe_chars(&input.name),
            input_type: match input.param_type {
                ParamType::String => WorkflowInputType::String,
                ParamType::Text => WorkflowInputType::Text,
                ParamType::Integer => WorkflowInputType::Integer,
                ParamType::Boolean => WorkflowInputType::Boolean,
            },
            required: input.required,
            description: input
                .description
                .as_deref()
                .map(without_unsafe_chars_multiline),
            default: input.default.clone().map(|mut default| {
                without_unsafe_chars_json(&mut default);
                default
            }),
        })
        .collect()
}

/// The workspaces whose repository the owner chooses, cleaned for display.
fn workspaces_of(definition: &WorkflowDefinition) -> Vec<WorkflowWorkspaceView> {
    definition
        .chosen_repositories()
        .map(|repository| WorkflowWorkspaceView {
            name: without_unsafe_chars(&repository.name),
            description: repository
                .description
                .as_deref()
                .map(without_unsafe_chars_multiline),
            base_branch: repository.base_branch.as_deref().map(without_unsafe_chars),
        })
        .collect()
}

/// The violations a failed load stands for, cleaned for display.
fn violations_of(error: TaskError) -> Vec<String> {
    let violations = match error {
        TaskError::InvalidDefinition { violations } => violations,
        other => vec![other.to_string()],
    };
    violations
        .iter()
        .map(|violation| without_unsafe_chars_multiline(violation))
        .collect()
}

/// `POST /control/v1/workflows/validate` — every violation of workflow
/// source text, like `narsor validate`.
///
/// The client sends the definition itself: the server never opens a file
/// that a request names, so this works the same on every server. Text over
/// the size of any real definition is refused before it is parsed.
async fn post_validate_workflow(
    Json(request): Json<ValidateWorkflowRequest>,
) -> Result<Json<ValidateWorkflowResponse>, ApiError> {
    if request.source.len() > MAX_WORKFLOW_SOURCE_BYTES {
        return Err(ProtocolError::bad_request(
            "workflow_too_large",
            "the text is too large to be a workflow definition",
        )
        .into());
    }
    Ok(Json(blocking(move || verdict_on(&request.source)).await?))
}

/// The verdict on workflow source: all violations at once, or the reason
/// the text cannot be read as a definition at all.
fn verdict_on(source: &str) -> ValidateWorkflowResponse {
    let refused = |violations: Vec<String>| ValidateWorkflowResponse {
        valid: false,
        name: None,
        version: None,
        state_count: 0,
        initial_state: None,
        inputs: Vec::new(),
        workspaces: Vec::new(),
        violations,
    };
    let clean = |text: String| without_unsafe_chars_multiline(&text);
    match narsor_engine::workflow::validate_source(source) {
        Err(error) => refused(vec![clean(error.to_string())]),
        Ok(violations) if !violations.is_empty() => {
            refused(violations.iter().map(|v| clean(v.to_string())).collect())
        }
        Ok(_) => match narsor_engine::workflow::load_from_str(source) {
            Ok(definition) => ValidateWorkflowResponse {
                valid: true,
                name: Some(without_unsafe_chars(&definition.name)),
                version: Some(definition.version),
                state_count: definition.states.len(),
                initial_state: Some(without_unsafe_chars(&definition.initial_state)),
                inputs: inputs_of(&definition),
                workspaces: workspaces_of(&definition),
                violations: Vec::new(),
            },
            Err(error) => refused(vec![clean(error.to_string())]),
        },
    }
}

// ---------------------------------------------------------------------------
// Repositories
// ---------------------------------------------------------------------------

/// `GET /control/v1/repositories`.
async fn get_repositories(
    State(state): State<AppState>,
) -> Result<Json<RepositoryListResponse>, ApiError> {
    let catalogue = state.catalogue.snapshot();
    let listing = blocking(move || catalogue.repositories().list())
        .await?
        .map_err(registry_refusal)?;
    Ok(Json(RepositoryListResponse {
        repositories: listing.entries.iter().map(repository_view).collect(),
        unreadable: listing
            .failures
            .iter()
            .map(|failure| {
                let file = failure
                    .path
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_default();
                without_unsafe_chars(&format!("{file}: {}", failure.reason))
            })
            .collect(),
    }))
}

/// `POST /control/v1/repositories` — registers one, validated exactly as
/// `narsor repo add` does it.
async fn post_repository(
    State(state): State<AppState>,
    Json(request): Json<CreateRepositoryRequest>,
) -> Result<(StatusCode, Json<RepositoryView>), ApiError> {
    for (field, text) in [("id", Some(&request.id)), ("remote", Some(&request.remote))] {
        if text.is_some_and(|text| *text != without_unsafe_chars(text)) {
            return Err(ProtocolError::bad_request(
                "invalid_repository",
                format!("the {field} contains control characters"),
            )
            .into());
        }
    }
    if !state.local && !is_remote_git_url(&request.remote) {
        return Err(ProtocolError::bad_request(
            "invalid_repository",
            "this server is not a trusted local daemon: a repository must be a remote git URL \
             (https, ssh or user@host:path), not a path on the server's disk",
        )
        .into());
    }
    let clean = |text: Option<String>| text.map(|text| without_unsafe_chars(&text));
    let entry = RepositoryEntry::described(
        &request.id,
        &request.remote,
        clean(request.name),
        clean(request.provider),
        clean(request.default_branch),
        clean(request.description),
    );
    let registry = RepositoryRegistry::new(&state.catalog_dir);
    let view = repository_view(&entry);
    blocking(move || registry.add(entry))
        .await?
        .map_err(registry_refusal)?;
    Ok((StatusCode::CREATED, Json(view)))
}

/// `DELETE /control/v1/repositories/:id` — answers the entry it removed;
/// an id nobody registered is `404`.
async fn delete_repository(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<RepositoryView>, ApiError> {
    let registry = RepositoryRegistry::new(&state.catalog_dir);
    let removed = blocking(move || registry.remove(&id))
        .await?
        .map_err(|error| match error {
            // An id that cannot name an entry names none.
            RegistryError::InvalidId { .. } => ProtocolError::NotFound,
            other => registry_refusal(other),
        })?;
    Ok(Json(repository_view(&removed)))
}

/// `GET /control/v1/repositories/:id/branches` — the branches the
/// repository's remote has. An id nobody registered is `404`; a remote that
/// cannot be listed is an error with its reason, never an empty list.
async fn get_repository_branches(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<RepositoryBranchesResponse>, ApiError> {
    let catalogue = state.catalogue.snapshot();
    let entry = blocking(move || catalogue.repositories().get(&id))
        .await?
        .map_err(|error| match error {
            // An id that cannot name an entry names none.
            RegistryError::InvalidId { .. } => ProtocolError::NotFound,
            other => registry_refusal(other),
        })?
        .ok_or(ProtocolError::NotFound)?;
    // A remote a set's author wrote never reaches the server user's own
    // git setup.
    let access = if entry.is_from_set() {
        catalog_sets(&state)?.listing_access()
    } else {
        ListingAccess::User
    };
    let lister = Arc::clone(&state.branch_lister);
    let branches = blocking(move || lister.list_branches(&entry.remote, &access))
        .await?
        .map_err(branch_listing_refusal)?;
    Ok(Json(RepositoryBranchesResponse {
        branches: branches
            .iter()
            .map(|name| without_unsafe_chars(name))
            .collect(),
    }))
}

/// What a listing that gave no branches is to the caller.
fn branch_listing_refusal(error: BranchListError) -> ProtocolError {
    let reason = without_unsafe_chars(&error.to_string());
    match error {
        BranchListError::Refused(_) => ProtocolError::bad_request("branches_refused", reason),
        BranchListError::TimedOut { .. } | BranchListError::Failed(_) => {
            ProtocolError::unavailable("branches_unavailable", reason)
        }
    }
}

fn repository_view(entry: &RepositoryEntry) -> RepositoryView {
    RepositoryView {
        id: without_unsafe_chars(&entry.id),
        name: without_unsafe_chars(&entry.name),
        provider: without_unsafe_chars(&entry.provider),
        remote: without_unsafe_chars(&without_userinfo(&entry.remote)),
        default_branch: entry.default_branch.as_deref().map(without_unsafe_chars),
        description: entry
            .description
            .as_deref()
            .map(without_unsafe_chars_multiline),
    }
}

/// Whether `remote` names a git server rather than the server's own disk:
/// an `https`/`ssh`/`git` URL or an scp-like `[user@]host:path`.
fn is_remote_git_url(remote: &str) -> bool {
    // Checked as given, not trimmed: what is validated is what gets stored.
    // Whitespace, control characters and backslashes are where parsers
    // disagree about where a URL ends.
    if remote.is_empty()
        || remote.chars().any(|ch| ch.is_whitespace() || ch == '\\')
        || without_unsafe_chars(remote) != remote
    {
        return false;
    }
    // `ext::cmd` and `fd::n` are git transports that run commands, and
    // `file:` is the server's own disk; none is a git server.
    if remote.contains("::") {
        return false;
    }
    if let Some((scheme, rest)) = remote.split_once("://") {
        let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
        let host = authority.rsplit('@').next().unwrap_or_default();
        return matches!(
            scheme.to_ascii_lowercase().as_str(),
            "https" | "ssh" | "git"
        ) && !host.is_empty()
            && !host.starts_with(['-', ':']);
    }
    if remote.starts_with(['/', '.', '~', '-']) {
        return false;
    }
    // scp-like: a host, then a colon before any slash.
    remote.split_once(':').is_some_and(|(host, path)| {
        !host.is_empty()
            && !host.contains('/')
            && !path.is_empty()
            && !host.eq_ignore_ascii_case("file")
            && !host.rsplit('@').next().unwrap_or_default().starts_with('-')
    })
}

/// A remote URL without the credentials it may embed
/// (`https://user:token@host/…`): a client shows it, it never needs them.
fn without_userinfo(remote: &str) -> String {
    let Some((scheme, rest)) = remote.split_once("://") else {
        return remote.to_string();
    };
    let (authority, path) = rest
        .find(['/', '?', '#'])
        .map_or((rest, ""), |at| rest.split_at(at));
    match authority.rsplit_once('@') {
        Some((_, host)) => format!("{scheme}://{host}{path}"),
        None => remote.to_string(),
    }
}

/// What a refused registry operation is to the caller.
fn registry_refusal(error: RegistryError) -> ProtocolError {
    match error {
        RegistryError::DuplicateId { id, .. } => ProtocolError::conflict(
            "repository_exists",
            format!("repository '{id}' is already registered"),
        ),
        RegistryError::NotFound { .. } => ProtocolError::NotFound,
        RegistryError::SetEntry { .. } => ProtocolError::conflict(
            "repository_in_set",
            without_unsafe_chars(&error.to_string()),
        ),
        RegistryError::InvalidId { .. }
        | RegistryError::InvalidRemote { .. }
        | RegistryError::InvalidGitCredential { .. } => ProtocolError::bad_request(
            "invalid_repository",
            without_unsafe_chars_multiline(&error.to_string()),
        ),
        other => ProtocolError::Internal(other.to_string()),
    }
}

// ---------------------------------------------------------------------------
// Catalog sets
// ---------------------------------------------------------------------------

/// The sets handle, or `503` on a server that updates no sets.
fn catalog_sets(state: &AppState) -> Result<Arc<CatalogSets>, ApiError> {
    state
        .catalog_sets
        .clone()
        .ok_or_else(|| ApiError::Unavailable {
            code: "catalog_sets_unavailable",
            message: "this server does not update catalog sets".to_string(),
        })
}

/// `GET /control/v1/catalog-sets` — the registered sets with their copy,
/// their updates and their problems.
async fn get_catalog_sets(
    State(state): State<AppState>,
) -> Result<Json<CatalogSetListResponse>, ApiError> {
    let sets = catalog_sets(&state)?;
    Ok(Json(blocking(move || sets.list()).await?))
}

/// `POST /control/v1/catalog-sets/update` — records the owner's request,
/// wakes the server loop and answers `202` with the list at once: the
/// update itself can take minutes (KTD10). The body is a JSON object (`{}`
/// for every set); a body that is not one, or that has an unknown field, is
/// a `400` with its reason.
async fn post_catalog_sets_update(
    State(state): State<AppState>,
    payload: Result<Json<CatalogSetUpdateRequest>, JsonRejection>,
) -> Result<(StatusCode, Json<CatalogSetListResponse>), ApiError> {
    let sets = catalog_sets(&state)?;
    let Json(request) = payload.map_err(|rejection| ApiError::Request {
        code: "invalid_request",
        message: without_unsafe_chars(&rejection.body_text()),
    })?;
    let list = blocking(move || {
        sets.request(request.prefix.as_deref())?;
        Ok::<_, UpdateRefusal>(sets.list())
    })
    .await?
    .map_err(|refusal| {
        let message = without_unsafe_chars_multiline(&refusal.to_string());
        match refusal {
            UpdateRefusal::Unknown(_) => ApiError::Missing {
                code: "catalog_set_not_found",
                message,
            },
            UpdateRefusal::NotUsable { .. } => ApiError::Refused {
                code: "catalog_set_not_usable",
                message,
            },
        }
    })?;
    Ok((StatusCode::ACCEPTED, Json(list)))
}

/// `POST /control/v1/catalog-sets/check` — wakes the server loop for a
/// local check of `catalog-sets.yaml` now and answers `202` with the list
/// at once. It asks for no git update: the pass updates only a due set, for
/// example one whose registration changed. The body is ignored.
async fn post_catalog_sets_check(
    State(state): State<AppState>,
) -> Result<(StatusCode, Json<CatalogSetListResponse>), ApiError> {
    let sets = catalog_sets(&state)?;
    let list = blocking(move || {
        sets.check();
        sets.list()
    })
    .await?;
    Ok((StatusCode::ACCEPTED, Json(list)))
}

/// `POST /control/v1/catalog-sets/forget-host-key` — forgets the SSH host
/// key the server recorded for a host of a set fetch, so the next fetch
/// records the key the host has now. `200` also when no key was recorded
/// (`forgotten: false`); a text that names no host is a `400`.
async fn post_catalog_sets_forget_host_key(
    State(state): State<AppState>,
    payload: Result<Json<CatalogSetForgetHostKeyRequest>, JsonRejection>,
) -> Result<Json<CatalogSetForgetHostKeyResponse>, ApiError> {
    let sets = catalog_sets(&state)?;
    let Json(request) = payload.map_err(|rejection| ApiError::Request {
        code: "invalid_request",
        message: without_unsafe_chars(&rejection.body_text()),
    })?;
    let (host, forgotten) = blocking(move || sets.forget_host_key(&request.host))
        .await?
        .map_err(|error| match error {
            ForgetHostKeyError::InvalidHost(message) => ApiError::Request {
                code: "invalid_host",
                message,
            },
            ForgetHostKeyError::Store(_) => ApiError::Internal(error.to_string()),
        })?;
    Ok(Json(CatalogSetForgetHostKeyResponse {
        host: without_unsafe_chars(&host),
        forgotten,
    }))
}

mod catalogue;
mod task_image;

#[cfg(test)]
mod catalog_set_tests;

#[cfg(test)]
mod task_image_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use axum::response::IntoResponse;

    fn validate(source: String) -> axum::response::Response {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        runtime
            .block_on(post_validate_workflow(Json(ValidateWorkflowRequest {
                source,
            })))
            .into_response()
    }

    #[test]
    fn validation_reads_the_sent_text_and_refuses_text_too_large_for_a_definition() {
        let template = narsor_engine::workflows::builtin("template")
            .expect("the built-in exists")
            .source
            .to_string();
        let oversized = "#".repeat(MAX_WORKFLOW_SOURCE_BYTES + 1);

        assert_eq!(validate(template).status(), StatusCode::OK);
        assert_eq!(validate(oversized).status(), StatusCode::BAD_REQUEST);
    }
}
