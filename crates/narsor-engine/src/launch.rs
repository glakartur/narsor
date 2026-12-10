//! Resolving a create-task request into a backend and a sealed launch spec.
//!
//! [`CatalogLaunchResolver`] is the one place configuration, the repository
//! registry, the workflow and the owner's request meet. It only *reads*:
//! every check runs before the control plane is asked to store anything, so
//! a refused request leaves no task, no assignment and no command behind
//! (U6: "without persisting a partial assignment").
//!
//! # Precedence
//!
//! * **Backend** — the request's explicit `backend`, else the owner default
//!   (R10): the override the owner chose through the control plane, which
//!   fills in `backend` before resolution, else the configured
//!   `server.defaults.backend`. An existing task never re-resolves, so changing the
//!   default moves no task.
//! * **Base image** — a step's `image` wins over the workflow's
//!   `globals.image`, which wins over the repository's `base_image` (R15,
//!   deprecated: it logs a warning). On a backend that runs images the
//!   global task image of `runtime.yaml` is the last fallback, and only
//!   when it has no components (KTD9). The step overrides are recorded
//!   separately, each with its [`ImageSource`].
//! * **Task image** — a task on a backend that runs no images seals the
//!   global task image of `runtime.yaml`, scripts included, when the
//!   catalogue defines one (KTD8).
//! * **Harness** — the request, else the profile, else the live default
//!   harness selection. Since U7 this is only the task's *fallback* (R42
//!   reversed): a running task follows the installation's live default,
//!   which the control plane hands its runner with every answer
//!   ([`LaunchResolver::default_harness`]) as long as the task's backend
//!   runs it. Only a workflow's own `harness:` pins an action.
//! * **Profile** — the request, else `server.defaults.profile`.
//! * **Resources** — the request, else the backend's default, never above
//!   the backend's maximum.
//!
//! This module sits above `crate::environment`, which keeps only the
//! configuration and the resolver contract.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;

use serde_json::Value;
use tokio::sync::watch;

pub use narsor_protocol::controller::TaskDefaultHarness;
pub use narsor_protocol::controller::WorkspaceRequest;

use crate::automations::{
    AutomationCatalog, AutomationCatalogError, AutomationCatalogLoad, AutomationScript, HookPhase,
};
use crate::domain::{
    ActionConfig, BackendId, Context, DecisionConfig, GitIdentity, ImageSource, ImageSpec,
    RefOrigin, RepositoryDefinition, RepositorySource, ResolvedEnvironment, ResolvedImage,
    ResourceProfile, SchemaVersion, SecretDelivery, SecretReference, TaskLaunchSpec,
    TaskRepository, TaskRepositorySource, TaskWorkspace, WorkflowDefinition,
};
use crate::persistence::{DefaultHarnessSelector, HarnessSelectionSnapshot};
use crate::registry::{RepositoryEntry, RepositoryRegistry};
use crate::workflow::TemplateScope;
use crate::workflows::WorkflowResolver;
use crate::workspace::provisioner::check_ref;
use narsor_protocol::display::without_unsafe_chars;

use crate::environment::backend::{BackendRecord, SlotReleaseTimings};
use crate::environment::catalog::{EnvironmentCatalog, LocatedRuntime};
use crate::environment::image::NoTagResolution;

use crate::environment::image::ImageResolver;
use crate::environment::profile::{ProfileRecord, TaskImageConfig, DEFAULT_PROFILE};
use crate::environment::resolver::{LaunchError, LaunchIntent, LaunchResolver, ResolvedLaunch};

/// The harness registry and the live default harness.
pub trait HarnessDefaults: Send + Sync {
    /// Harnesses this build can run.
    fn supported(&self) -> Vec<String>;
    /// The default for agent steps that name none, right now.
    fn default_harness(&self) -> String;
    /// The default running tasks follow (U7), when it can change while they
    /// run; `None` for a fixed default, which running tasks need not hear.
    fn live_default(&self) -> Option<String> {
        None
    }
    /// A receiver woken by every change of [`Self::live_default`]; `None`
    /// for a fixed default.
    fn live_changes(&self) -> Option<watch::Receiver<u64>> {
        None
    }
}

/// Fixed harness defaults.
#[derive(Debug, Clone)]
pub struct StaticHarnessDefaults {
    supported: Vec<String>,
    default: String,
}

impl StaticHarnessDefaults {
    /// Fixed `supported` and `default`.
    pub fn new(supported: Vec<String>, default: impl Into<String>) -> Self {
        Self {
            supported,
            default: default.into(),
        }
    }

    /// This build's registry with `default` as the default.
    pub fn builtin(default: impl Into<String>) -> Self {
        let supported = crate::engine::HarnessRegistry::defaults()
            .supported()
            .into_iter()
            .map(str::to_string)
            .collect();
        Self::new(supported, default)
    }
}

impl HarnessDefaults for StaticHarnessDefaults {
    fn supported(&self) -> Vec<String> {
        self.supported.clone()
    }

    fn default_harness(&self) -> String {
        self.default.clone()
    }
}

impl HarnessDefaults for DefaultHarnessSelector {
    fn supported(&self) -> Vec<String> {
        self.current().supported
    }

    fn default_harness(&self) -> String {
        let HarnessSelectionSnapshot { effective, .. } = self.current();
        effective
    }

    fn live_default(&self) -> Option<String> {
        Some(self.current().effective)
    }

    fn live_changes(&self) -> Option<watch::Receiver<u64>> {
        Some(self.changes())
    }
}

/// The owner's configured defaults (R10, R16).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwnerDefaults {
    /// Backend of a task that names none.
    pub default_backend: String,
    /// Profile of a task that names none.
    pub default_profile: String,
    /// Host directories a local task may take as its workspace. Empty
    /// refuses them all.
    pub local_workspace_roots: Vec<PathBuf>,
}

impl OwnerDefaults {
    /// The defaults from resolved configuration.
    pub fn from_config(config: &crate::config::Resolved) -> Self {
        Self {
            default_backend: config.default_backend().to_string(),
            default_profile: config.default_profile().to_string(),
            local_workspace_roots: config
                .list(crate::config::SettingKey::LocalWorkspaceRoots)
                .into_iter()
                .map(PathBuf::from)
                .collect(),
        }
    }
}

/// The resolver over the on-disk catalogue.
pub struct CatalogLaunchResolver {
    catalog_root: PathBuf,
    catalog: EnvironmentCatalog,
    registry: RepositoryRegistry,
    workflows: WorkflowResolver,
    owner: OwnerDefaults,
    harness: Arc<dyn HarnessDefaults>,
    images: Arc<dyn ImageResolver>,
}

impl fmt::Debug for CatalogLaunchResolver {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CatalogLaunchResolver")
            .field("catalog_root", &self.catalog_root)
            .field("owner", &self.owner)
            .field("images", &self.images)
            .finish_non_exhaustive()
    }
}

impl CatalogLaunchResolver {
    /// A resolver over `catalog_root`, finding workflows through
    /// `workflows`. Image tags are not resolved until
    /// [`Self::with_image_resolver`] says how.
    pub fn new(
        catalog_root: impl Into<PathBuf>,
        workflows: WorkflowResolver,
        owner: OwnerDefaults,
        harness: Arc<dyn HarnessDefaults>,
    ) -> Self {
        let catalog_root = catalog_root.into();
        Self {
            catalog: EnvironmentCatalog::new(catalog_root.clone()),
            registry: RepositoryRegistry::new(&catalog_root),
            catalog_root,
            workflows,
            owner,
            harness,
            images: Arc::new(NoTagResolution),
        }
    }

    /// The resolver of a network server: no built-in `local` backend, so a
    /// task on `local` is refused at creation (R13).
    pub fn without_builtin_local(mut self) -> Self {
        self.catalog = self.catalog.without_builtin_local();
        self
    }

    /// Resolves `resolve`-policy tags through `images`.
    pub fn with_image_resolver(mut self, images: Arc<dyn ImageResolver>) -> Self {
        self.images = images;
        self
    }

    fn backend(&self, intent: &LaunchIntent) -> Result<(BackendId, BackendRecord), LaunchError> {
        let requested = intent
            .backend
            .clone()
            .unwrap_or_else(|| self.owner.default_backend.clone());
        let backend_id = BackendId::parse(requested)?;
        let record = self
            .usable_backend(&backend_id)
            .map_err(|error| match error {
                LaunchError::UnknownBackend(id)
                    if !self.catalog.has_builtin_local() && id == BackendRecord::LOCAL_ID =>
                {
                    LaunchError::NoBuiltinLocal {
                        from_default: intent.backend.is_none(),
                    }
                }
                error => error,
            })?;
        Ok((backend_id, record))
    }

    /// The registered record of `backend_id`, refused when it is unusable.
    fn usable_backend(&self, backend_id: &BackendId) -> Result<BackendRecord, LaunchError> {
        let record = self
            .catalog
            .backend(backend_id.as_str())?
            .ok_or_else(|| LaunchError::UnknownBackend(backend_id.to_string()))?;
        let problems = record.problems();
        if !problems.is_empty() {
            return Err(LaunchError::InvalidBackend {
                id: backend_id.to_string(),
                problems,
            });
        }
        Ok(record)
    }

    /// The canonical form of a host directory a local task may work on.
    ///
    /// A local workspace is copied into the task's storage, so a path chosen
    /// by a workflow definition (or built from its inputs) must not be able
    /// to name any directory of the host: it has to be absolute and, once
    /// symlinks and `..` are resolved, lie inside one of the owner's
    /// `server.local_workspace_roots`. The sealed spec keeps the canonical path, so
    /// nothing is re-resolved later.
    fn allowed_local_directory(&self, path: &str) -> Result<String, LaunchError> {
        let refuse = |reason: String| LaunchError::UnsupportedWorkspace(reason);
        let requested = std::path::Path::new(path);
        if !requested.is_absolute() {
            return Err(refuse(format!(
                "local workspace '{path}' is not an absolute path"
            )));
        }
        let canonical = requested
            .canonicalize()
            .map_err(|error| refuse(format!("local workspace '{path}' cannot be used: {error}")))?;
        if !canonical.is_dir() {
            return Err(refuse(format!(
                "local workspace '{path}' is not a directory"
            )));
        }
        let allowed = self.owner.local_workspace_roots.iter().any(|root| {
            root.canonicalize()
                .is_ok_and(|root| canonical.starts_with(root))
        });
        if !allowed {
            return Err(refuse(format!(
                "local workspace '{}' is outside every directory listed in \
                 'local_workspace_roots'",
                canonical.display()
            )));
        }
        canonical
            .to_str()
            .map(str::to_string)
            .ok_or_else(|| refuse("local workspace path is not valid UTF-8".to_string()))
    }

    fn workflow(&self, intent: &LaunchIntent) -> Result<WorkflowDefinition, LaunchError> {
        let definition = self.catalogue_workflow(&intent.workflow_id)?;
        if definition.version != intent.workflow_version {
            return Err(LaunchError::WorkflowVersionMismatch {
                workflow: intent.workflow_id.clone(),
                requested: intent.workflow_version,
                available: definition.version,
            });
        }
        Ok(definition)
    }

    /// The catalogue's valid definition of workflow `workflow_id`.
    fn catalogue_workflow(&self, workflow_id: &str) -> Result<WorkflowDefinition, LaunchError> {
        let unknown = |message: String| LaunchError::UnknownWorkflow {
            workflow: workflow_id.to_string(),
            message,
        };
        let resolved = self
            .workflows
            .resolve_name(workflow_id)
            .map_err(|error| unknown(error.to_string()))?;
        let problems = resolved
            .validate()
            .map_err(|error| unknown(error.to_string()))?;
        if !problems.is_empty() {
            return Err(LaunchError::InvalidWorkflow {
                workflow: workflow_id.to_string(),
                problems: problems.iter().map(ToString::to_string).collect(),
            });
        }
        resolved.load().map_err(|error| unknown(error.to_string()))
    }

    /// The profile `id`, refused when it is not defined unless
    /// `absent_is_empty`, which makes a missing one the empty profile.
    fn profile(&self, id: String, absent_is_empty: bool) -> Result<ProfileRecord, LaunchError> {
        let record = match self.catalog.profile(&id)? {
            Some(record) => record,
            None if absent_is_empty => ProfileRecord::empty(id.clone()),
            None => return Err(LaunchError::UnknownProfile(id)),
        };
        let problems = record.problems();
        if !problems.is_empty() {
            return Err(LaunchError::InvalidProfile { id, problems });
        }
        Ok(record)
    }

    /// The runtime catalogue in use, refused when it has problems.
    fn runtime(&self) -> Result<Option<LocatedRuntime>, LaunchError> {
        let runtime = self.catalog.runtime()?;
        if let Some(runtime) = &runtime {
            let problems = runtime.catalog.problems();
            if !problems.is_empty() {
                return Err(LaunchError::InvalidRuntime(problems));
            }
        }
        Ok(runtime)
    }

    fn resolve_image(
        &self,
        field: &str,
        spec: &ImageSpec,
        source: ImageSource,
    ) -> Result<ResolvedImage, LaunchError> {
        let reference = spec.check().map_err(|error| LaunchError::InvalidImage {
            field: field.to_string(),
            error,
        })?;
        let (digest, tag_resolved) = match &reference.digest {
            Some(digest) => (digest.clone(), false),
            None => {
                let digest = self.images.resolve_tag(&reference).map_err(|reason| {
                    LaunchError::UnresolvedImage {
                        field: field.to_string(),
                        reference: spec.reference.clone(),
                        reason,
                    }
                })?;
                (digest, true)
            }
        };
        Ok(ResolvedImage {
            reference: spec.reference.clone(),
            pinned: reference.pinned(&digest),
            digest,
            tag_resolved,
            source,
        })
    }

    /// The global task image as a backend that runs images runs it: its
    /// base when it has no components, else the image `narsor-cli image
    /// build` recorded for the current definition.
    fn global_task_image(
        &self,
        global: &TaskImageConfig,
        backend_id: &BackendId,
        workflow: &str,
    ) -> Result<ResolvedImage, LaunchError> {
        if global.components.is_empty() {
            return self.resolve_image(
                "runtime.yaml task_image.base",
                &global.base,
                ImageSource::GlobalTaskImage,
            );
        }
        let Some(built) = &global.built else {
            return Err(LaunchError::TaskImageNeedsBuild {
                backend: backend_id.to_string(),
                workflow: workflow.to_string(),
            });
        };
        // `home` first: a rebuild would not fix it.
        if let Some(component) = global.components.iter().find(|c| !c.home.is_empty()) {
            return Err(LaunchError::TaskImageHomeUnsupported {
                backend: backend_id.to_string(),
                component: component.name.clone(),
            });
        }
        if built.fingerprint != global.fingerprint() {
            return Err(LaunchError::TaskImageStale {
                backend: backend_id.to_string(),
                workflow: workflow.to_string(),
                image: built.image.clone(),
            });
        }
        self.resolve_image(
            "runtime.yaml task_image.built.image",
            &ImageSpec::pinned(built.image.clone()),
            ImageSource::GlobalTaskImage,
        )
    }

    /// The repositories the task works on and the workspace it clones: one
    /// [`TaskRepository`] per repository of the definition, primary first.
    ///
    /// Returns the registry entry of the primary repository, which decides the
    /// base image. A repository the workflow names starts on its
    /// `base_branch`; one chosen when the task is created starts on the
    /// chosen branch, then its `base_branch`. Either falls back to the
    /// registry's default branch, and either may be pinned to a chosen commit.
    fn workspace(
        &self,
        intent: &LaunchIntent,
        definition: &WorkflowDefinition,
        backend_id: &BackendId,
        backend: &BackendRecord,
        secrets: &mut SecretSet,
    ) -> Result<(Option<RepositoryEntry>, TaskWorkspace), LaunchError> {
        let inputs = match &intent.inputs {
            Value::Null => Value::Object(Default::default()),
            other => other.clone(),
        };
        let context = Context::new();
        let scope = TemplateScope::from_execution(&inputs, &context)
            .map_err(|error| LaunchError::InvalidInputs(error.to_string()))?
            .with_task_fields(intent.ticket.as_deref(), intent.title.as_deref());
        // Errors name the field the author wrote: `globals.workspace` in a
        // `v1` file, the repository's own entry in a `v2` one.
        let field = |repository: &RepositoryDefinition, field: &str| match definition.source_schema
        {
            SchemaVersion::V1 => format!("globals.workspace.{field}"),
            SchemaVersion::V2 => format!("globals.repositories[{}].{field}", repository.name),
        };
        let render = |template: &str, field: &str| {
            scope
                .render(template, field)
                .map_err(|error| LaunchError::InvalidInputs(error.to_string()))
        };

        let choices = workspace_choices(intent, definition)?;
        let primary = definition.primary_repository();
        let ordered = primary.into_iter().chain(
            definition
                .repositories
                .iter()
                .filter(|repository| !repository.primary),
        );

        let mut primary_entry = None;
        let mut repositories = Vec::new();
        for definition_repository in ordered {
            let name = definition_repository.name.as_str();
            let choice = choices.get(name).cloned().unwrap_or_default();
            let (repository, user_ref, workflow_ref) = match &definition_repository.source {
                RepositorySource::Local { path } => {
                    if backend.kind.runs_container_images() {
                        return Err(LaunchError::UnsupportedWorkspace(format!(
                            "workflow '{}' works on a local folder, which cannot travel to \
                             backend '{backend_id}'",
                            definition.id
                        )));
                    }
                    let path = self.allowed_local_directory(&render(
                        path,
                        &field(definition_repository, "path"),
                    )?)?;
                    repositories.push(TaskRepository::new(
                        name,
                        TaskRepositorySource::Local { path },
                    ));
                    continue;
                }
                RepositorySource::Git { repository } => {
                    let workflow_ref = match &definition_repository.base_branch {
                        Some(branch) => Some(render(branch, &field(definition_repository, "ref"))?),
                        None => None,
                    };
                    (repository.clone(), None, workflow_ref)
                }
                RepositorySource::Chosen => (
                    choice.repository.unwrap_or_default(),
                    choice.branch,
                    definition_repository.base_branch.clone(),
                ),
            };
            let (entry, task_repository) = self.git_repository(
                Some(name),
                &repository,
                GitRefs {
                    user: user_ref.as_deref(),
                    workflow: workflow_ref.as_deref(),
                    commit: choice.commit.as_deref(),
                },
                backend_id,
                backend,
                secrets,
            )?;
            if definition_repository.primary {
                primary_entry = entry.clone();
            }
            repositories.push(task_repository);
        }
        Ok((primary_entry, TaskWorkspace { repositories }))
    }

    /// Resolves one Git repository: a registry entry, or on a local backend a
    /// local Git directory outside the registry.
    ///
    /// A repository without a chosen commit is pinned by the runner when it
    /// first clones it, on every backend.
    fn git_repository(
        &self,
        name: Option<&str>,
        repository: &str,
        refs: GitRefs<'_>,
        backend_id: &BackendId,
        backend: &BackendRecord,
        secrets: &mut SecretSet,
    ) -> Result<(Option<RepositoryEntry>, TaskRepository), LaunchError> {
        let entry = match self.registry.get(repository)? {
            Some(entry) => entry,
            None if !backend.kind.runs_container_images()
                && std::path::Path::new(repository).is_dir() =>
            {
                let repository = self.allowed_local_directory(repository)?;
                let output = std::process::Command::new("git")
                    .args(["-C", &repository, "rev-parse", "HEAD"])
                    .output()
                    .map_err(|error| {
                        LaunchError::UnsupportedWorkspace(format!(
                            "could not read local Git workspace '{repository}': {error}"
                        ))
                    })?;
                if !output.status.success() {
                    return Err(LaunchError::UnsupportedWorkspace(format!(
                        "local workspace '{repository}' is not a Git repository"
                    )));
                }
                let commit = String::from_utf8_lossy(&output.stdout).trim().to_string();
                GitIdentity::check_commit(&commit)?;
                let name = name
                    .map(str::to_string)
                    .unwrap_or_else(|| crate::domain::repository_name(&repository));
                return Ok((
                    None,
                    TaskRepository::new(
                        name,
                        TaskRepositorySource::Git(Box::new(GitIdentity {
                            repository: None,
                            remote_url: repository,
                            commit,
                            git_ref: None,
                            ref_origin: None,
                            credential: None,
                        })),
                    ),
                ));
            }
            None => return Err(LaunchError::UnknownRepository(repository.to_string())),
        };
        // A commit — explicit, or a workflow `ref` that already is one —
        // pins the workspace now. Otherwise the runner pins it when it first
        // clones the repository (D74), the same on a local backend and on one
        // that runs images; resuming never clones again.
        // Without a workflow `ref`, the branch of the repository configuration
        // is used; with neither, the clone takes the remote's `HEAD`.
        let named_ref = entry.named_ref(refs.user, refs.workflow);
        let branch = named_ref.as_ref().map(|(git_ref, _)| git_ref.clone());
        let (commit, git_ref, ref_origin) = match (refs.commit, named_ref) {
            (Some(commit), _) => (commit.to_string(), None, None),
            (None, Some((git_ref, RefOrigin::Workflow)))
                if GitIdentity::check_commit(&git_ref).is_ok() =>
            {
                (git_ref, None, None)
            }
            (None, Some((git_ref, origin))) => (String::new(), Some(git_ref), Some(origin)),
            (None, None) => (String::new(), None, None),
        };
        if !commit.is_empty() {
            GitIdentity::check_commit(&commit)?;
        }
        let credential = match &entry.git_credential {
            Some(name) => Some(secrets.require(
                backend_id,
                backend,
                name,
                &format!("repository '{}'", entry.id),
            )?),
            None => None,
        };
        let identity = GitIdentity {
            repository: Some(entry.id.clone()),
            remote_url: entry.remote.clone(),
            commit,
            git_ref,
            ref_origin,
            credential,
        };
        let name = name.map(str::to_string).unwrap_or_else(|| entry.id.clone());
        let mut task_repository =
            TaskRepository::new(name, TaskRepositorySource::Git(Box::new(identity)));
        task_repository.branch = branch;
        Ok((Some(entry), task_repository))
    }

    fn harness(
        &self,
        intent: &LaunchIntent,
        profile: &ProfileRecord,
        definition: &WorkflowDefinition,
        backend_id: &BackendId,
        backend: &BackendRecord,
    ) -> Result<String, LaunchError> {
        let supported = self.harness.supported();
        let selected = intent
            .harness
            .clone()
            .or_else(|| profile.harness.clone())
            .unwrap_or_else(|| self.harness.default_harness());
        // Every harness the task may run: the fallback harness (the live
        // default is followed at run time, D56) plus each one a step names
        // literally (a templated one is only known at run time).
        let mut needed = BTreeSet::from([selected.clone()]);
        for state in definition.states.values() {
            if let Some(step) = state.action.as_ref().and_then(ActionConfig::harness_step) {
                needed.extend(step.harness.iter().filter(|h| !h.contains("{{")).cloned());
            }
            if let Some(DecisionConfig::Agent(agent)) = &state.decision {
                needed.extend(agent.harness.iter().filter(|h| !h.contains("{{")).cloned());
            }
        }
        for harness in needed {
            if !supported.contains(&harness) {
                return Err(LaunchError::UnsupportedHarness {
                    reason: format!("this build supports {}", supported.join(", ")),
                    harness,
                });
            }
            if let Some(reason) = backend.harness_refusal(backend_id, &harness) {
                return Err(LaunchError::UnsupportedHarness { reason, harness });
            }
        }
        Ok(selected)
    }

    fn resources(
        &self,
        intent: &LaunchIntent,
        backend_id: &BackendId,
        backend: &BackendRecord,
    ) -> Result<ResourceProfile, LaunchError> {
        let resources = intent.resources.unwrap_or(backend.limits.default_resources);
        let problems = resources.problems();
        if !problems.is_empty() {
            return Err(LaunchError::InvalidResources(problems.join("; ")));
        }
        let max = backend.limits.max_resources();
        if !resources.fits_within(&max) {
            return Err(LaunchError::InvalidResources(format!(
                "{resources} exceed backend '{backend_id}''s limit of {max}"
            )));
        }
        Ok(resources)
    }

    /// Resolves an already-loaded workflow definition into a sealed launch.
    ///
    /// The local daemon uses this path after resolving a workflow reference
    /// (which may be a local file rather than a catalogue name).  It keeps
    /// that compatibility at the API boundary while applying exactly the
    /// same backend, environment, workspace, and snapshot rules as a
    /// control-plane create request.
    pub fn resolve_definition(
        &self,
        intent: &LaunchIntent,
        definition: WorkflowDefinition,
    ) -> Result<ResolvedLaunch, LaunchError> {
        let (backend_id, backend) = self.backend(intent)?;
        let mut secrets = SecretSet::default();
        let (repository, workspace) =
            self.workspace(intent, &definition, &backend_id, &backend, &mut secrets)?;

        let profile_id = intent
            .profile
            .clone()
            .unwrap_or_else(|| self.owner.default_profile.clone());
        // Only the implicit default may be absent: a fresh installation runs
        // without any profile file, but a profile someone *named* and nobody
        // defined is a mistake worth reporting.
        let absent_is_empty = intent.profile.is_none() && profile_id == DEFAULT_PROFILE;
        let (mut environment, profile) = self.environment(EnvironmentRequest {
            definition: &definition,
            backend_id: &backend_id,
            backend: &backend,
            repository: repository.as_ref(),
            profile_id,
            absent_is_empty,
            secrets,
        })?;
        environment.harness = self.harness(intent, &profile, &definition, &backend_id, &backend)?;
        let environment = environment.sealed();
        let resources = self.resources(intent, &backend_id, &backend)?;
        let inputs = match &intent.inputs {
            Value::Null => Value::Object(Default::default()),
            other => other.clone(),
        };
        let spec = TaskLaunchSpec::new(
            definition.id.clone(),
            definition.version,
            inputs,
            workspace,
            environment,
            resources,
        )
        .with_definition(&definition)
        .map_err(|error| LaunchError::InvalidWorkflow {
            workflow: definition.id.clone(),
            problems: vec![format!("the definition cannot be snapshotted: {error}")],
        })?
        .with_labels(intent.ticket.clone(), intent.title.clone());
        Ok(ResolvedLaunch { backend_id, spec })
    }

    /// Re-resolves the catalogue-derived environment of the sealed `spec` of
    /// a task on `backend_id`, with the rules of creation (see
    /// [`LaunchResolver::resolve_environment`]).
    ///
    /// Everything the task chose at creation stays: the definition snapshot
    /// decides the images, the stored profile id the profile, the stored
    /// workspace the repository and its git credentials, and the stored
    /// fallback harness is kept as it is.
    fn refreshed_environment(
        &self,
        backend_id: &BackendId,
        spec: &TaskLaunchSpec,
    ) -> Result<ResolvedEnvironment, LaunchError> {
        let backend = self.usable_backend(backend_id)?;
        let definition = spec
            .definition()
            .map_err(|error| LaunchError::InvalidWorkflow {
                workflow: spec.workflow_id.clone(),
                problems: vec![error.to_string()],
            })?;
        // The flat secret set does not say where each reference came from,
        // so the workspace's references are rebuilt from its git identities.
        let mut secrets = SecretSet::default();
        for credential in spec
            .workspace
            .git_identities()
            .filter_map(|identity| identity.credential.as_ref())
        {
            secrets.insert(credential.clone());
        }
        // The repository's `base_image` is only a fallback behind
        // `globals.image`, so its entry is read only when it can decide.
        let repository = match (
            &definition.globals.image,
            primary_registry_id(&definition, &spec.workspace),
        ) {
            (None, Some(id)) => Some(
                self.registry
                    .get(id)?
                    .ok_or_else(|| LaunchError::UnknownRepository(id.to_string()))?,
            ),
            _ => None,
        };
        let profile_id = spec.environment.profile.id.clone();
        // The default profile without a profile file is the empty profile,
        // as the implicit default is at creation; any other id must exist.
        let absent_is_empty = profile_id == DEFAULT_PROFILE;
        let (mut environment, _) = self.environment(EnvironmentRequest {
            definition: &definition,
            backend_id,
            backend: &backend,
            repository: repository.as_ref(),
            profile_id,
            absent_is_empty,
            secrets,
        })?;
        environment.harness = spec.environment.harness.clone();
        Ok(environment.sealed())
    }

    /// The catalogue-derived environment of a task, sealed: base and step
    /// images, the task image, the runtime bundle, the profile with its tools
    /// and secret references. Shared by creation and refresh, so an unchanged
    /// catalogue yields the same identity on both paths.
    ///
    /// Returned unsealed and without a harness, beside the profile it was
    /// resolved with: the caller picks the fallback harness (creation from
    /// the profile, a refresh keeps the stored one), then seals it.
    fn environment(
        &self,
        request: EnvironmentRequest<'_>,
    ) -> Result<(ResolvedEnvironment, ProfileRecord), LaunchError> {
        let EnvironmentRequest {
            definition,
            backend_id,
            backend,
            repository,
            profile_id,
            absent_is_empty,
            mut secrets,
        } = request;
        let located = self.runtime()?;
        let runtime = located.as_ref().map(|located| &located.catalog);
        let task_image = runtime.and_then(|runtime| runtime.task_image.as_ref());
        let base_image = match (&definition.globals.image, repository) {
            (Some(image), _) => Some(self.resolve_image(
                "globals.image",
                image,
                ImageSource::Workflow {
                    workflow: definition.id.clone(),
                },
            )?),
            (
                None,
                Some(RepositoryEntry {
                    id,
                    base_image: Some(image),
                    ..
                }),
            ) => {
                tracing::warn!(
                    repository = %id,
                    workflow = %definition.id,
                    "repository base_image is deprecated; set 'globals.image' in the workflow \
                     or the global task image in runtime.yaml"
                );
                Some(self.resolve_image(
                    &format!("repository '{id}' base_image"),
                    image,
                    ImageSource::Repository {
                        repository: id.clone(),
                    },
                )?)
            }
            _ => match task_image {
                Some(global) if backend.kind.runs_container_images() => {
                    let image = self.global_task_image(global, backend_id, &definition.id)?;
                    require_task_image_secrets(global, backend_id, backend, &mut secrets)?;
                    Some(image)
                }
                _ => None,
            },
        };
        if base_image.is_none() && backend.kind.runs_container_images() {
            return Err(LaunchError::MissingBaseImage {
                backend: backend_id.to_string(),
                repository: repository.map(|entry| entry.id.clone()),
                workflow: definition.id.clone(),
            });
        }
        // The local controller builds its Docker-mode image from the sealed
        // definition, so a local task carries it whatever the mode is now:
        // a later mode switch still finds it (KTD8).
        let sealed_task_image = match (task_image, &located) {
            (Some(global), Some(located)) if !backend.kind.runs_container_images() => Some(
                global
                    .seal(&located.script_dir)
                    .map_err(LaunchError::InvalidRuntime)?,
            ),
            _ => None,
        };

        let mut state_ids: Vec<_> = definition.states.keys().collect();
        state_ids.sort();
        let mut step_images = BTreeMap::new();
        for state_id in state_ids {
            if let Some(image) = &definition.states[state_id].image {
                let resolved = self.resolve_image(
                    &format!("states.{state_id}.image"),
                    image,
                    ImageSource::Step {
                        workflow: definition.id.clone(),
                        state: state_id.clone(),
                    },
                )?;
                step_images.insert(state_id.clone(), resolved);
            }
        }

        let profile = self.profile(profile_id, absent_is_empty)?;
        let bundle = runtime.and_then(|runtime| runtime.bundle.as_ref());
        let runtime_bundle = match (bundle, backend.kind.runs_container_images()) {
            (Some(bundle), true) => Some(self.resolve_image(
                "runtime.yaml bundle",
                bundle,
                ImageSource::RuntimeBundle,
            )?),
            (None, true) => return Err(LaunchError::MissingRuntimeBundle(backend_id.to_string())),
            (_, false) => None,
        };
        let mut tools = BTreeMap::new();
        for tool in &profile.tools {
            let spec = runtime
                .and_then(|runtime| runtime.tools.get(tool))
                .ok_or_else(|| LaunchError::UnknownTool {
                    profile: profile.id.clone(),
                    tool: tool.clone(),
                })?;
            let resolved = self.resolve_image(
                &format!("runtime.yaml tools.{tool}"),
                spec,
                ImageSource::Tool { tool: tool.clone() },
            )?;
            tools.insert(tool.clone(), resolved);
        }
        for name in &profile.secrets {
            secrets.require(
                backend_id,
                backend,
                name,
                &format!("profile '{}'", profile.id),
            )?;
        }

        let environment = ResolvedEnvironment {
            base_image,
            step_images,
            runtime_bundle,
            tools,
            profile: profile.resolve(),
            harness: String::new(),
            secrets: secrets.0.into_values().collect(),
            task_image: sealed_task_image,
            identity: String::new(),
        };
        Ok((environment, profile))
    }
}

/// What a task's environment is resolved from besides the catalogue (see
/// [`CatalogLaunchResolver::environment`]).
struct EnvironmentRequest<'a> {
    definition: &'a WorkflowDefinition,
    backend_id: &'a BackendId,
    backend: &'a BackendRecord,
    /// Registry entry of the primary repository: its deprecated `base_image`
    /// is a base image fallback.
    repository: Option<&'a RepositoryEntry>,
    profile_id: String,
    /// Whether a missing `profile_id` is the empty profile, not an error.
    absent_is_empty: bool,
    /// The secret references the workspace already needs.
    secrets: SecretSet,
}

/// The registry id of the primary repository of a sealed `workspace`, when
/// the definition has one and it came from the registry.
fn primary_registry_id<'a>(
    definition: &WorkflowDefinition,
    workspace: &'a TaskWorkspace,
) -> Option<&'a str> {
    let primary = definition.primary_repository()?;
    let repository = workspace
        .repositories
        .iter()
        .find(|repository| repository.name == primary.name)?;
    match &repository.source {
        TaskRepositorySource::Git(identity) => identity.repository.as_deref(),
        TaskRepositorySource::Local { .. } => None,
    }
}

/// The input a Git workspace takes its whole repository from, if any.
/// What a task starts a Git repository on: the branch the owner chose, the
/// workflow's `base_branch`, and a pinned commit.
#[derive(Debug, Clone, Copy)]
struct GitRefs<'a> {
    user: Option<&'a str>,
    workflow: Option<&'a str>,
    commit: Option<&'a str>,
}

/// What the owner chose for the workspaces, by workspace name, checked
/// against the definition: a blank value is no choice; a workspace the
/// workflow leaves to be chosen needs a repository; one whose repository the
/// workflow names takes only a commit; a local folder takes nothing. A branch
/// `git` could not use is refused here, when the task is created, rather
/// than when a runner clones.
fn workspace_choices(
    intent: &LaunchIntent,
    definition: &WorkflowDefinition,
) -> Result<BTreeMap<String, WorkspaceRequest>, LaunchError> {
    let refuse = |message: String| Err(LaunchError::InvalidWorkspaceChoice(message));
    let mut choices = BTreeMap::new();
    for (name, choice) in &intent.workspaces {
        let shown = without_unsafe_chars(name);
        let Some(repository) = definition.repositories.iter().find(|r| &r.name == name) else {
            return refuse(format!(
                "workflow '{}' has no workspace '{shown}'",
                definition.id
            ));
        };
        let choice = without_blanks(choice);
        match &repository.source {
            RepositorySource::Local { .. } if choice != WorkspaceRequest::default() => {
                return refuse(format!(
                    "workspace '{shown}' is a local folder; nothing can be chosen for it"
                ));
            }
            RepositorySource::Git { .. }
                if choice.repository.is_some() || choice.branch.is_some() =>
            {
                return refuse(format!(
                    "workspace '{shown}' works on the repository the workflow names; only a \
                     commit can be chosen for it"
                ));
            }
            _ => {}
        }
        if let Some(branch) = &choice.branch {
            check_ref(&shown, branch).map_err(|error| {
                LaunchError::InvalidWorkspaceChoice(format!(
                    "the branch chosen for workspace '{shown}' is not usable: {}",
                    without_unsafe_chars(&error.to_string())
                ))
            })?;
        }
        choices.insert(name.clone(), choice);
    }
    if let Some(missing) = definition.chosen_repositories().find(|repository| {
        choices
            .get(&repository.name)
            .is_none_or(|c| c.repository.is_none())
    }) {
        return refuse(format!(
            "workspace '{}' of workflow '{}' needs a repository chosen for it",
            without_unsafe_chars(&missing.name),
            definition.id
        ));
    }
    Ok(choices)
}

/// `choice` with every blank value (after trimming) taken as no value.
fn without_blanks(choice: &WorkspaceRequest) -> WorkspaceRequest {
    let given = |value: &Option<String>| {
        value
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
    };
    WorkspaceRequest {
        repository: given(&choice.repository),
        branch: given(&choice.branch),
        commit: given(&choice.commit),
    }
}

/// Requires every secret of the global task image and of its components
/// from the backend, delivered where the image's tools read them.
fn require_task_image_secrets(
    global: &TaskImageConfig,
    backend_id: &BackendId,
    backend: &BackendRecord,
    secrets: &mut SecretSet,
) -> Result<(), LaunchError> {
    let image = global
        .secrets
        .iter()
        .map(|secret| (secret, "runtime.yaml task_image".to_string()));
    let components = global.components.iter().flat_map(|component| {
        component.secrets.iter().map(move |secret| {
            let wanted_by = format!("runtime.yaml task_image component '{}'", component.name);
            (secret, wanted_by)
        })
    });
    for (secret, wanted_by) in image.chain(components) {
        let delivery = match (&secret.env, &secret.file) {
            (Some(env), None) => SecretDelivery::Env(env.clone()),
            (None, Some(file)) => SecretDelivery::File(file.clone()),
            // The catalogue's problems refuse anything else before this.
            _ => continue,
        };
        secrets.require_delivered(backend_id, backend, &secret.name, &delivery, &wanted_by)?;
    }
    Ok(())
}

/// The secret references a task collects, deduplicated by name.
#[derive(Default)]
struct SecretSet(BTreeMap<String, SecretReference>);

impl SecretSet {
    /// Requires `name` from the backend, delivered as `delivery` rather
    /// than as the backend registers it. A name the set already holds with
    /// another delivery is refused.
    fn require_delivered(
        &mut self,
        backend_id: &BackendId,
        backend: &BackendRecord,
        name: &str,
        delivery: &SecretDelivery,
        wanted_by: &str,
    ) -> Result<(), LaunchError> {
        let mut reference = backend.secret_reference(backend_id, name).ok_or_else(|| {
            LaunchError::UnregisteredSecret {
                secret: name.to_string(),
                backend: backend_id.to_string(),
                wanted_by: wanted_by.to_string(),
            }
        })?;
        reference.delivery = delivery.clone();
        self.insert_unique(reference)
    }

    /// Adds `reference`, refusing one whose name the set holds with another
    /// delivery, and one delivered to the target (an environment variable
    /// or a file) of another secret.
    fn insert_unique(&mut self, reference: SecretReference) -> Result<(), LaunchError> {
        if let Some(present) = self.0.get(&reference.name) {
            if present.delivery != reference.delivery {
                return Err(LaunchError::InvalidRuntime(vec![format!(
                    "secret '{}' is delivered as {} and as {}",
                    reference.name, present.delivery, reference.delivery
                )]));
            }
        }
        if let Some(other) = self
            .0
            .values()
            .find(|other| other.name != reference.name && other.delivery == reference.delivery)
        {
            return Err(LaunchError::InvalidRuntime(vec![format!(
                "secrets '{}' and '{}' are both delivered as {}",
                other.name, reference.name, reference.delivery
            )]));
        }
        self.insert(reference);
        Ok(())
    }

    fn require(
        &mut self,
        backend_id: &BackendId,
        backend: &BackendRecord,
        name: &str,
        wanted_by: &str,
    ) -> Result<SecretReference, LaunchError> {
        let reference = backend.secret_reference(backend_id, name).ok_or_else(|| {
            LaunchError::UnregisteredSecret {
                secret: name.to_string(),
                backend: backend_id.to_string(),
                wanted_by: wanted_by.to_string(),
            }
        })?;
        self.insert_unique(reference.clone())?;
        Ok(reference)
    }

    fn insert(&mut self, reference: SecretReference) {
        self.0.insert(reference.name.clone(), reference);
    }
}

impl LaunchResolver for CatalogLaunchResolver {
    fn check_backend(&self, backend: &BackendId) -> Result<(), LaunchError> {
        self.usable_backend(backend).map(|_| ())
    }

    fn slot_release_timings(&self, backend: &BackendId) -> Result<SlotReleaseTimings, LaunchError> {
        Ok(self.usable_backend(backend)?.limits.slot_release_timings())
    }

    fn configured_default_backend(&self) -> String {
        self.owner.default_backend.clone()
    }

    fn backend_record(&self, backend: &BackendId) -> Result<Option<BackendRecord>, LaunchError> {
        Ok(self.catalog.backend(backend.as_str())?)
    }

    fn default_harness(&self, backend: &BackendId) -> Option<TaskDefaultHarness> {
        let harness = self.harness.live_default()?;
        let record = match self.catalog.backend(backend.as_str()) {
            Ok(Some(record)) => record,
            Ok(None) => return None,
            Err(error) => {
                tracing::warn!(%backend, %error, "cannot read the backend to check the default harness");
                return None;
            }
        };
        Some(match record.harness_refusal(backend, &harness) {
            None => TaskDefaultHarness::Available { harness },
            Some(reason) => TaskDefaultHarness::Unavailable { reason, harness },
        })
    }

    fn default_harness_changes(&self) -> Option<watch::Receiver<u64>> {
        self.harness.live_changes()
    }

    fn resolve(&self, intent: &LaunchIntent) -> Result<ResolvedLaunch, LaunchError> {
        let definition = self.workflow(intent)?;
        self.resolve_definition(intent, definition)
    }

    fn resolve_environment(
        &self,
        backend: &BackendId,
        spec: &TaskLaunchSpec,
    ) -> Result<ResolvedEnvironment, LaunchError> {
        self.refreshed_environment(backend, spec)
    }

    fn workflow_definition(&self, workflow_id: &str) -> Result<WorkflowDefinition, LaunchError> {
        self.catalogue_workflow(workflow_id)
    }

    fn has_repository(&self, id: &str) -> Result<bool, LaunchError> {
        Ok(self.registry.get(id)?.is_some())
    }

    fn automation_catalog(&self) -> AutomationCatalogLoad {
        AutomationCatalog::new(&self.catalog_root).load()
    }

    fn automation_script(
        &self,
        automation: &str,
        phase: HookPhase,
    ) -> Result<AutomationScript, AutomationCatalogError> {
        AutomationCatalog::new(&self.catalog_root).script(automation, phase)
    }
}
