//! Assembling the environment of a controller spec (Phase B, U7).
//!
//! The server seals the task definition; the controller that runs the task
//! assembles the environment from its own configuration at the first start
//! and reports it. The rules are those the server applied before Phase B:
//!
//! * **Base image** — the spec's `base_image` (the workflow's
//!   `globals.image` or the repository's deprecated `base_image`, resolved by
//!   the server). Else, on a controller that runs tasks in images, the global
//!   task image of `runtime.yaml` with its secrets (KTD9).
//! * **Task image** — a local controller seals the global task image of
//!   `runtime.yaml`, scripts included, when the catalogue defines one (KTD8).
//! * **Runtime bundle** — required, by digest, on a controller that runs
//!   tasks in images; none on a local one.
//! * **Profile** — the spec's profile request; a missing file is the empty
//!   profile only when the request is not required.
//! * **Harness** — the owner's request, else the profile's, else the
//!   server's default at creation.
//! * **Secrets** — declared with their delivery by the profile and the task
//!   image; the controller's [`SecretLocator`] gives each its key. A
//!   repository's git credential is delivered for git only and is not part
//!   of the environment.
//! * **Local folders** — a local controller accepts only paths inside its
//!   allowed roots; a controller that runs tasks in images refuses them.
//! * **Resources** — the owner's request, else the controller's default,
//!   never above its maximum ([`task_resources`]).

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};

use narsor_model::domain::{
    ImageSource, ProfileRequest, ResolvedEnvironment, ResolvedImage, ResourceProfile,
    SecretDelivery, SecretReference, TaskLaunchSpec, TaskRepositorySource,
};

use super::catalog::{CatalogLayout, CatalogReader, LocatedRuntime};
use super::images::{global_task_image, resolve_image};
use super::profile::{ProfileRecord, DEFAULT_PROFILE};
use super::secrets::{task_image_secrets, SecretSet};

/// What a controller assembles environments from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnvironmentConfig {
    /// The catalogue root holding `runtime/runtime.yaml` and `profiles/`.
    pub catalog_dir: PathBuf,
    /// How the files under [`Self::catalog_dir`] are laid out.
    pub catalog_layout: CatalogLayout,
    /// How the controller runs tasks.
    pub kind: ControllerKind,
    /// How a secret's name becomes its key.
    pub secret_locator: SecretLocator,
}

/// How a controller runs tasks, with the settings that depend on it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ControllerKind {
    /// Processes or local containers on this host.
    Local {
        /// The host directories a task may take a local folder or a local Git
        /// repository from. Empty refuses them all.
        workspace_roots: Vec<PathBuf>,
    },
    /// Container images (Kubernetes).
    Images {
        /// What one task may use.
        resources: ResourceLimits,
    },
}

impl ControllerKind {
    /// Whether tasks run in container images.
    pub fn runs_container_images(&self) -> bool {
        matches!(self, Self::Images { .. })
    }
}

/// The task resources of a controller that runs tasks in images.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResourceLimits {
    /// What a task gets when it asks for nothing.
    pub default: ResourceProfile,
    /// The most one task may ask for.
    pub max: ResourceProfile,
}

/// How a secret's name becomes [`SecretReference::key`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SecretLocator {
    /// The key is the name: the entry of the local token store.
    ByName,
    /// The key is `<secret>/<name>`: one key of the named Kubernetes Secret.
    InSecret(String),
}

impl SecretLocator {
    /// The key of the secret `name`.
    pub fn key(&self, name: &str) -> String {
        match self {
            Self::ByName => name.to_string(),
            Self::InSecret(secret) => format!("{secret}/{name}"),
        }
    }

    /// A reference to the secret `name`, at its [key](Self::key).
    pub fn reference(
        &self,
        name: &str,
        tool: impl Into<String>,
        delivery: SecretDelivery,
    ) -> SecretReference {
        SecretReference::new(name, tool, self.key(name), delivery)
    }
}

/// Why an environment cannot be assembled: a readable message that names
/// what is missing or wrong.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnvironmentProblem(String);

impl EnvironmentProblem {
    fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }

    /// The message.
    pub fn message(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for EnvironmentProblem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for EnvironmentProblem {}

impl From<super::catalog::CatalogReadError> for EnvironmentProblem {
    fn from(error: super::catalog::CatalogReadError) -> Self {
        Self::new(error.to_string())
    }
}

impl From<super::images::ImageProblem> for EnvironmentProblem {
    fn from(problem: super::images::ImageProblem) -> Self {
        Self::new(problem.to_string())
    }
}

/// Assembles and seals the environment of the controller spec `spec` from
/// `config` (see the module documentation for the rules).
pub fn assemble(
    spec: &TaskLaunchSpec,
    config: &EnvironmentConfig,
) -> Result<ResolvedEnvironment, EnvironmentProblem> {
    if !spec.is_controller_environment() {
        return Err(EnvironmentProblem::new(
            "the server assembled this task's environment; a controller assembles only the \
             environment of a task created for it",
        ));
    }
    check_local_paths(spec, &config.kind)?;
    task_resources(spec, config)?;

    let reader = CatalogReader::with_layout(&config.catalog_dir, config.catalog_layout);
    let located = runtime(&reader)?;
    let runtime = located.as_ref().map(|located| &located.catalog);
    let global = runtime.and_then(|runtime| runtime.task_image.as_ref());
    let images = config.kind.runs_container_images();
    let mut secrets = SecretSet::default();

    let base_image = match (&spec.base_image, global) {
        (Some(image), _) => Some(image.clone()),
        (None, Some(global)) if images => {
            let image = global_task_image(global).map_err(|problem| {
                EnvironmentProblem::new(format!(
                    "the global task image of runtime.yaml cannot be the base image: {problem}"
                ))
            })?;
            for declared in task_image_secrets(global) {
                let reference = config.secret_locator.reference(
                    &declared.name,
                    declared.tool,
                    declared.delivery,
                );
                secrets
                    .insert_unique(reference)
                    .map_err(EnvironmentProblem::new)?;
            }
            Some(image)
        }
        (None, _) => None,
    };
    if base_image.is_none() && images {
        return Err(EnvironmentProblem::new(format!(
            "workflow '{}' has no base image: set 'globals.image' in the workflow or \
             'task_image' in runtime.yaml",
            spec.workflow_id
        )));
    }
    // The local controller builds its Docker-mode image from the sealed
    // definition, so a local task carries it whatever the mode is now.
    let sealed_task_image = match (global, &located) {
        (Some(global), Some(located)) if !images => Some(
            global
                .seal(&located.script_dir, located.sets_dir.as_deref())
                .map_err(|problems| {
                    EnvironmentProblem::new(format!(
                        "the task image of runtime.yaml cannot be sealed: {}",
                        problems.join("; ")
                    ))
                })?,
        ),
        _ => None,
    };

    let profile = profile(&reader, spec.profile.as_ref())?;
    let runtime_bundle =
        match (runtime.and_then(|runtime| runtime.bundle.as_ref()), images) {
            (Some(bundle), true) => Some(resolve_image(
                "runtime.yaml bundle",
                bundle,
                ImageSource::RuntimeBundle,
            )?),
            (None, true) => return Err(EnvironmentProblem::new(
                "runtime.yaml names no runtime bundle ('bundle'), which a task that runs in an \
                 image needs",
            )),
            (_, false) => None,
        };
    let tools = tools(runtime, &profile)?;
    for secret in &profile.secrets {
        let Some(delivery) = secret.delivery() else {
            continue; // Refused by the profile's problems.
        };
        let reference = config
            .secret_locator
            .reference(&secret.name, secret.tool(), delivery);
        secrets
            .insert_unique(reference)
            .map_err(EnvironmentProblem::new)?;
    }
    let harness = spec
        .harness
        .clone()
        .or_else(|| profile.harness.clone())
        .or_else(|| spec.default_harness.clone())
        .ok_or_else(|| {
            EnvironmentProblem::new(format!(
                "no harness for the task: neither the task, profile '{}' nor the server's \
                 default names one",
                profile.id
            ))
        })?;

    Ok(ResolvedEnvironment::unsealed(
        base_image,
        runtime_bundle,
        tools,
        profile.resolve(),
        harness,
        secrets.into_references(),
        sealed_task_image,
    )
    .sealed())
}

/// The resources of the task of `spec`: on a controller that runs tasks in
/// images the owner's request, else the controller's default, refused above
/// its maximum; `None` on a local controller, which ignores them.
pub fn task_resources(
    spec: &TaskLaunchSpec,
    config: &EnvironmentConfig,
) -> Result<Option<ResourceProfile>, EnvironmentProblem> {
    let ControllerKind::Images { resources: limits } = &config.kind else {
        return Ok(None);
    };
    let resources = spec.resources.unwrap_or(limits.default);
    let problems = resources.problems();
    if !problems.is_empty() {
        return Err(EnvironmentProblem::new(format!(
            "the task's resources are invalid: {}",
            problems.join("; ")
        )));
    }
    if !resources.fits_within(&limits.max) {
        return Err(EnvironmentProblem::new(format!(
            "the task asks for {resources}, more than this controller's limit of {}",
            limits.max
        )));
    }
    Ok(Some(resources))
}

/// The runtime catalogue in use, refused when it has problems.
fn runtime(reader: &CatalogReader) -> Result<Option<LocatedRuntime>, EnvironmentProblem> {
    let located = reader.runtime()?;
    if let Some(located) = &located {
        let problems = located.catalog.problems();
        if !problems.is_empty() {
            return Err(EnvironmentProblem::new(format!(
                "{} is invalid: {}",
                located.file.display(),
                problems.join("; ")
            )));
        }
    }
    Ok(located)
}

/// The profile `request` names, the implicit default when it names none.
fn profile(
    reader: &CatalogReader,
    request: Option<&ProfileRequest>,
) -> Result<ProfileRecord, EnvironmentProblem> {
    let (id, required) = match request {
        Some(request) => (request.id.as_str(), request.required),
        None => (DEFAULT_PROFILE, false),
    };
    let record = match reader.profile(id)? {
        Some(record) => record,
        None if !required => ProfileRecord::empty(id),
        None => {
            return Err(EnvironmentProblem::new(format!(
                "profile '{id}' is not defined in this controller's catalogue"
            )))
        }
    };
    let problems = record.problems();
    if !problems.is_empty() {
        return Err(EnvironmentProblem::new(format!(
            "profile '{id}' is invalid: {}",
            problems.join("; ")
        )));
    }
    Ok(record)
}

/// The tool packages `profile` names, pinned from the runtime catalogue.
fn tools(
    runtime: Option<&narsor_model::domain::runtime_catalog::RuntimeCatalog>,
    profile: &ProfileRecord,
) -> Result<BTreeMap<String, ResolvedImage>, EnvironmentProblem> {
    let mut tools = BTreeMap::new();
    for tool in &profile.tools {
        let spec = runtime
            .and_then(|runtime| runtime.tools.get(tool))
            .ok_or_else(|| {
                EnvironmentProblem::new(format!(
                    "profile '{}' names tool '{tool}', which runtime.yaml does not define",
                    profile.id
                ))
            })?;
        let resolved = resolve_image(
            &format!("runtime.yaml tools.{tool}"),
            spec,
            ImageSource::Tool { tool: tool.clone() },
        )?;
        tools.insert(tool.clone(), resolved);
    }
    Ok(tools)
}

/// Checks every local folder and local Git repository of the workspace: on
/// a local controller each must lie inside an allowed root; a controller
/// that runs tasks in images refuses them.
fn check_local_paths(
    spec: &TaskLaunchSpec,
    kind: &ControllerKind,
) -> Result<(), EnvironmentProblem> {
    for repository in &spec.workspace.repositories {
        let path = match &repository.source {
            TaskRepositorySource::Local { path } => path,
            TaskRepositorySource::Git(identity) if identity.repository.is_none() => {
                &identity.remote_url
            }
            TaskRepositorySource::Git(_) => continue,
        };
        match kind {
            ControllerKind::Images { .. } => {
                return Err(EnvironmentProblem::new(format!(
                    "workspace '{}' is the local folder '{path}', which a task that runs in an \
                     image cannot use",
                    repository.name
                )))
            }
            ControllerKind::Local { workspace_roots } => {
                check_allowed_directory(path, workspace_roots)?
            }
        }
    }
    Ok(())
}

/// Refuses `path` unless it is the canonical path (no symlink, no `..`) of
/// a directory that lies inside one of `roots`.
fn check_allowed_directory(path: &str, roots: &[PathBuf]) -> Result<(), EnvironmentProblem> {
    let refuse = |reason: String| Err(EnvironmentProblem::new(reason));
    let requested = Path::new(path);
    if !requested.is_absolute() {
        return refuse(format!("local workspace '{path}' is not an absolute path"));
    }
    let canonical = match requested.canonicalize() {
        Ok(canonical) => canonical,
        Err(error) => return refuse(format!("local workspace '{path}' cannot be used: {error}")),
    };
    if !canonical.is_dir() {
        return refuse(format!("local workspace '{path}' is not a directory"));
    }
    // The runner copies only the very path that was approved: a symlink or
    // `..` in it would make it refuse the task at its start.
    if canonical != requested {
        return refuse(format!(
            "local workspace '{path}' is not a canonical path; name it as '{}'",
            canonical.display()
        ));
    }
    let allowed = roots.iter().any(|root| {
        root.canonicalize()
            .is_ok_and(|root| canonical.starts_with(root))
    });
    if !allowed {
        return refuse(format!(
            "local workspace '{}' is outside every directory this controller allows \
             (controller.local.workspace_roots)",
            canonical.display()
        ));
    }
    Ok(())
}
