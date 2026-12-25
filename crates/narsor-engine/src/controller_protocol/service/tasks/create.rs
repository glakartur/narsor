//! Creating tasks: fresh, sealed and replayed.

use crate::catalogue::CatalogueSnapshot;
use crate::controller_protocol::error::{ProtocolError, ProtocolResult};
use crate::controller_protocol::service::{parse_identifier, ProtocolService};
use crate::controller_protocol::wire::*;
use crate::domain::catalog_set::{split_qualified, Lookup, SetItemKind};
use crate::domain::{
    normalize_label, LabelError, ResourceProfile, TaskId, TICKET_MAX_CHARS, TITLE_MAX_CHARS,
};
use crate::environment::{LaunchError, LaunchIntent};
use crate::orchestration::{NewTask, OwnerRef, TaskProvenance};
use narsor_protocol::controller::RuntimeKind;

impl ProtocolService {
    /// Creates a queued task for `owner`, idempotently by task id.
    ///
    /// An id already taken by another owner's task is answered `NotFound`,
    /// exactly like every other request about that task: a conflict would
    /// confirm to this owner that the other task exists.
    pub fn create_task(
        &self,
        owner: &OwnerRef,
        request: CreateTaskRequest,
    ) -> ProtocolResult<TaskSummary> {
        self.create_task_from(&self.catalogue(), owner, request, None)
    }

    /// [`Self::create_task`] for an observer, whose task records where it
    /// came from (R19). The provenance is not part of the request digest:
    /// a retry from another run of the observer is the same request.
    /// The names, the workflow and the repositories come from `catalogue`.
    pub(crate) fn create_task_from(
        &self,
        catalogue: &CatalogueSnapshot,
        owner: &OwnerRef,
        request: CreateTaskRequest,
        provenance: Option<TaskProvenance>,
    ) -> ProtocolResult<TaskSummary> {
        let request_digest = request_digest(&request)?;
        let task_id = match request.task_id {
            Some(task_id) => parse_identifier(TaskId::parse(task_id))?,
            None => TaskId::parse(format!("task-{}", uuid::Uuid::new_v4().simple()))
                .expect("a generated task id is always valid"),
        };
        match self.control.task(&task_id) {
            Ok(existing) if existing.owner != *owner => return Err(ProtocolError::NotFound),
            // A retry of the identical request: the task it created, even if
            // the configuration it resolved against — a limit, an image —
            // changed since. Resolving again could only
            // produce a spurious conflict (U10).
            Ok(existing) if existing.request_digest.as_deref() == Some(&request_digest) => {
                return self.summarize(&existing);
            }
            Ok(_) | Err(crate::orchestration::OrchestrationError::TaskNotFound(_)) => {}
            Err(error) => return Err(error.into()),
        }
        catalogue.approved().map_err(launch_refusal)?;
        // Resolution reads configuration only; a refusal here returns before
        // the control plane is asked to store anything, so an invalid backend
        // limit, an unregistered secret, an unsupported harness or a missing
        // image leaves no task and no assignment behind (U6).
        let mut launch = request.launch;
        let lookup = provenance.as_ref().map_or(Lookup::Request, |provenance| {
            run_lookup(&provenance.observer_name)
        });
        self.resolve_launch_names(catalogue, lookup, &mut launch)?;
        let runtime = match lookup {
            Lookup::InSet(prefix) => task_runtime(catalogue, Some(prefix)),
            Lookup::LocalCatalog => task_runtime(catalogue, None),
            Lookup::Request => workflow_runtime(catalogue, &launch.workflow_id),
        };
        let ticket = normalize_label("ticket", launch.ticket.as_deref(), TICKET_MAX_CHARS)
            .map_err(label_refusal)?;
        let title = normalize_label("title", launch.title.as_deref(), TITLE_MAX_CHARS)
            .map_err(label_refusal)?;
        let spec = self
            .launch
            .resolve(
                catalogue,
                &LaunchIntent {
                    workflow_id: launch.workflow_id,
                    workflow_version: launch.workflow_version,
                    inputs: launch.inputs,
                    workspaces: launch.workspaces,
                    profile: launch.profile,
                    harness: launch.harness,
                    resources: launch.resources.map(|resources| {
                        ResourceProfile::new(resources.cpu_millicores, resources.memory_mib)
                    }),
                    ticket,
                    title,
                },
            )
            .map_err(launch_refusal)?;
        let new = NewTask::new(task_id, owner.clone(), spec)
            .with_request_digest(request_digest)
            .with_provenance(provenance)
            .with_runtime(runtime);
        self.create_sealed_task_from(new)
    }

    /// Resolves the workflow id and the chosen repository ids of `launch` by
    /// the lookup rule of catalog sets (KTD12), where they are written
    /// (`lookup`): the owner's request, or the script of an automation's
    /// run ([`run_lookup`]). A refused name refuses the task.
    pub(crate) fn resolve_launch_names(
        &self,
        catalogue: &CatalogueSnapshot,
        lookup: Lookup<'_>,
        launch: &mut LaunchRequest,
    ) -> ProtocolResult<()> {
        launch.workflow_id = catalogue
            .resolve_reference(SetItemKind::Workflow, &launch.workflow_id, lookup)
            .map_err(launch_refusal)?;
        for workspace in launch.workspaces.values_mut() {
            if let Some(repository) = &workspace.repository {
                let resolved = catalogue
                    .resolve_reference(SetItemKind::Repository, repository, lookup)
                    .map_err(launch_refusal)?;
                workspace.repository = Some(resolved);
            }
        }
        Ok(())
    }

    /// Persists an already-resolved task through the same idempotent
    /// admission path as [`Self::create_task`].
    ///
    /// The local API resolves workflow references before they become a
    /// generic control-plane request: local file paths are meaningful to the
    /// daemon, but must never be stored as remote launch input.  The caller
    /// supplies the digest of its stable submission envelope, while this
    /// method retains all task-id ownership, replay, queueing, and scheduler
    /// semantics in one place.
    pub fn create_sealed_task(
        &self,
        owner: &OwnerRef,
        task_id: TaskId,
        request_digest: String,
        spec: crate::domain::TaskLaunchSpec,
    ) -> ProtocolResult<TaskSummary> {
        // The client resolved the workflow name before it sealed the spec,
        // so its id names the set of a set workflow.
        let runtime = workflow_runtime(&self.catalogue(), &spec.workflow_id);
        let new = NewTask::new(task_id, owner.clone(), spec)
            .with_request_digest(request_digest)
            .with_runtime(runtime);
        self.create_sealed_task_from(new)
    }

    fn create_sealed_task_from(&self, new: NewTask) -> ProtocolResult<TaskSummary> {
        let owner = &new.owner;
        let task_id = new.task_id.clone();
        match self.control.task(&task_id) {
            Ok(existing) if existing.owner != *owner => return Err(ProtocolError::NotFound),
            Ok(existing) if existing.request_digest == new.request_digest => {
                return self.summarize(&existing);
            }
            Ok(_) | Err(crate::orchestration::OrchestrationError::TaskNotFound(_)) => {}
            Err(error) => return Err(error.into()),
        }
        let owner = owner.clone();
        let record = self.control.create_task(new).map_err(|error| match error {
            // Created by another owner between the check above and now.
            crate::orchestration::OrchestrationError::TaskConflict(_)
                if self.someone_else_owns(&owner, &task_id).unwrap_or(true) =>
            {
                ProtocolError::NotFound
            }
            other => other.into(),
        })?;
        self.notify(&record.task_id);
        self.reschedule();
        self.owned_summary(&owner, &record.task_id)
    }

    /// Returns an existing sealed submission before a local caller performs
    /// any current workflow or environment resolution.  The submission
    /// envelope, not today's catalogue, defines replay identity.
    pub fn replay_sealed_task(
        &self,
        owner: &OwnerRef,
        task_id: &TaskId,
        request_digest: &str,
    ) -> ProtocolResult<Option<TaskSummary>> {
        match self.control.task(task_id) {
            Ok(existing) if existing.owner != *owner => Err(ProtocolError::NotFound),
            Ok(existing) if existing.request_digest.as_deref() == Some(request_digest) => {
                self.summarize(&existing).map(Some)
            }
            Ok(existing) => Err(ProtocolError::conflict(
                "task_conflict",
                format!(
                    "task '{}' already exists with a different submission",
                    existing.task_id
                ),
            )),
            Err(crate::orchestration::OrchestrationError::TaskNotFound(_)) => Ok(None),
            Err(error) => Err(error.into()),
        }
    }
}

/// Digest of a create request — what an identical retry presents again.
fn request_digest(request: &CreateTaskRequest) -> ProtocolResult<String> {
    let value = serde_json::to_value(request)
        .map_err(|error| ProtocolError::Internal(format!("cannot digest a request: {error}")))?;
    Ok(crate::domain::canonical_sha256(&value))
}

/// A launch that did not resolve, as the owner sees it: a `400` naming the
/// reason, a `409` before the first approval, or a bare `500` when the catalogue could not even be read.
pub(crate) fn launch_refusal(error: LaunchError) -> ProtocolError {
    if error.is_internal() {
        ProtocolError::Internal(error.to_string())
    } else if matches!(error, LaunchError::NoCatalogue) {
        // The same request succeeds after the first approval.
        ProtocolError::conflict(error.code(), error.to_string())
    } else {
        ProtocolError::bad_request(error.code(), error.to_string())
    }
}

/// Where the names of a task that a run of `automation` creates are
/// written: in the automation's set for a set automation, in the local
/// catalogue for a local one (its script is catalogue content too).
pub(crate) fn run_lookup(automation: &str) -> Lookup<'_> {
    match split_qualified(automation) {
        Some((prefix, _)) => Lookup::InSet(prefix),
        None => Lookup::LocalCatalog,
    }
}

/// The catalog set whose task runtime a task created in an item of `set`
/// uses: the set's own runtime when it has one, else the owner's (`None`).
fn task_runtime(catalogue: &CatalogueSnapshot, set: Option<&str>) -> Option<String> {
    let key = catalogue.runtime_for(RuntimeKind::Runner, set);
    key.set().map(str::to_string)
}

/// [`task_runtime`] of a task that a person or a client creates: the set of
/// its resolved workflow, none for a local workflow.
fn workflow_runtime(catalogue: &CatalogueSnapshot, workflow_id: &str) -> Option<String> {
    let set = split_qualified(workflow_id).map(|(prefix, _)| prefix);
    task_runtime(catalogue, set)
}

/// A ticket or title that failed validation, as the owner sees it.
fn label_refusal(error: LabelError) -> ProtocolError {
    ProtocolError::bad_request("invalid_task_label", error.to_string())
}
