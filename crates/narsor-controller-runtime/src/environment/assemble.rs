//! Assembling the environment of a controller spec (Phase B, U7).
//!
//! The server seals the task definition; the controller that runs the task
//! assembles the environment from its own configuration and the task image
//! the owner published, at the first start and at a refresh, and reports
//! it. No controller reads `runtime.yaml`: it is the definition a client
//! checks, builds and publishes.
//!
//! * **Base image** — on a controller that runs images, the published task
//!   image (KTD4), pinned with its components; none in the local process
//!   mode. What the controller can run is its [`ImageCapability`], the one it
//!   reports with its heartbeat: Kubernetes runs only a registry image built
//!   for its Pod user, without host files (`home`); the local Docker mode
//!   runs a registry image or a local image of its own daemon, built for its
//!   user.
//! * **Runtime bundle** — required, by digest, on a controller that runs
//!   tasks in images (Kubernetes), from its own configuration (KTD6); none
//!   on a local one.
//! * **Tools** — those the profile names, by digest, from the published
//!   record.
//! * **Profile** — the spec's profile request; a missing file is the empty
//!   profile only when the request is not required.
//! * **Harness** — the owner's request, else the profile's, else the
//!   server's default at creation.
//! * **Secrets** — declared with their delivery by the profile and the
//!   published record (the image's own and its components'); the
//!   controller's [`SecretLocator`] gives each its key. A repository's git
//!   credential is delivered for git only and is not part of the
//!   environment.
//! * **Local folders** — a local controller accepts only paths inside its
//!   allowed roots; a controller that runs tasks in images refuses them.
//! * **Resources** — the owner's request, else the controller's default,
//!   never above its maximum ([`task_resources`]).
//!
//! The record comes from the server, which a controller does not have to
//! trust: it is checked again ([`record_problems`]) before anything of it is
//! used.

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};

use narsor_model::domain::task_image_record::record_problems;
use narsor_model::domain::{
    HomeSource, ImageSource, ImageSpec, PinnedImageComponent, ProfileRequest, ResolvedEnvironment,
    ResolvedImage, ResourceProfile, SecretDelivery, SecretReference, TaskLaunchSpec,
    TaskRepositorySource,
};
use narsor_protocol::controller::{
    ImageCapability, ImageUser, TaskImageRecord, TaskImageReference, TaskImageSecret,
};

use super::catalog::{CatalogLayout, CatalogReader};
use super::images::{published_image, resolve_image};
use super::profile::{ProfileRecord, DEFAULT_PROFILE};
use super::secrets::SecretSet;

/// The setting that names the runtime bundle of a Kubernetes controller.
pub const RUNTIME_BUNDLE_ENV: &str = "NARSOR_RUNTIME_BUNDLE";

/// What a controller assembles environments from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnvironmentConfig {
    /// The catalogue root holding `profiles/`.
    pub catalog_dir: PathBuf,
    /// How the files under [`Self::catalog_dir`] are laid out.
    pub catalog_layout: CatalogLayout,
    /// How the controller runs tasks.
    pub kind: ControllerKind,
    /// How a secret's name becomes its key.
    pub secret_locator: SecretLocator,
    /// What task image the controller can run: the capability it reports
    /// with its heartbeat. `None` in the local process mode.
    pub image_capability: ImageCapability,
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
        /// The Narsor runtime bundle every task Pod materializes (R20), as
        /// the controller's configuration names it ([`RUNTIME_BUNDLE_ENV`]
        /// or `runtime_bundle` of the backend configuration); `None` when
        /// neither names one.
        runtime_bundle: Option<String>,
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
/// `config` and `task_image`, the record the owner published (`None`
/// before the first publication); see the module documentation for the
/// rules.
pub fn assemble(
    spec: &TaskLaunchSpec,
    config: &EnvironmentConfig,
    task_image: Option<&TaskImageRecord>,
) -> Result<ResolvedEnvironment, EnvironmentProblem> {
    if !spec.is_controller_environment() {
        return Err(EnvironmentProblem::new(
            "the server assembled this task's environment; a controller assembles only the \
             environment of a task created for it",
        ));
    }
    check_local_paths(spec, &config.kind)?;
    task_resources(spec, config)?;
    if let Some(record) = task_image {
        let problems = record_problems(record);
        if !problems.is_empty() {
            return Err(EnvironmentProblem::new(format!(
                "the published task image is invalid: {}",
                problems.join("; ")
            )));
        }
    }

    let (base_image, image_components) = match base_image(&config.image_capability, task_image)? {
        Some((image, components)) => (Some(image), components),
        None => (None, Vec::new()),
    };
    let runtime_bundle = match &config.kind {
        ControllerKind::Images {
            runtime_bundle: Some(bundle),
            ..
        } => Some(resolve_image(
            &format!("the runtime bundle ({RUNTIME_BUNDLE_ENV})"),
            &ImageSpec::pinned(bundle.clone()),
            ImageSource::RuntimeBundle,
        )?),
        ControllerKind::Images {
            runtime_bundle: None,
            ..
        } => {
            return Err(EnvironmentProblem::new(format!(
                "this controller names no runtime bundle, which a task that runs in an image \
                 needs: set {RUNTIME_BUNDLE_ENV} in the controller's environment or \
                 runtime_bundle in its Kubernetes backend configuration"
            )))
        }
        ControllerKind::Local { .. } => None,
    };

    let reader = CatalogReader::with_layout(&config.catalog_dir, config.catalog_layout);
    let profile = profile(&reader, spec.profile.as_ref())?;
    let tools = tools(task_image, &profile)?;
    let mut secrets = SecretSet::default();
    for declared in task_image.into_iter().flat_map(record_secrets) {
        let reference =
            config
                .secret_locator
                .reference(&declared.name, declared.tool, declared.delivery);
        secrets
            .insert_unique(reference)
            .map_err(EnvironmentProblem::new)?;
    }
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
        None,
    )
    .with_image_components(image_components)
    .sealed())
}

/// The base image of a controller with `capability`, pinned from `record`
/// with its components; `None` for a controller that runs no images. A
/// record this controller cannot run is refused with the cause.
fn base_image(
    capability: &ImageCapability,
    record: Option<&TaskImageRecord>,
) -> Result<Option<(ResolvedImage, Vec<PinnedImageComponent>)>, EnvironmentProblem> {
    let (user, own_daemon, kubernetes) = match capability {
        ImageCapability::Docker { daemon_id, user } => (*user, Some(daemon_id.as_str()), false),
        ImageCapability::Registry { user } => (*user, None, true),
        ImageCapability::None | ImageCapability::Unrecognized => return Ok(None),
    };
    let Some(record) = record else {
        return Err(EnvironmentProblem::new(
            "no task image is published, and this controller runs tasks in an image: build and \
             publish one with `narsor-cli image build`",
        ));
    };
    match &record.image {
        TaskImageReference::Local { daemon_id, .. } if kubernetes => {
            return Err(EnvironmentProblem::new(format!(
                "the published task image is a local image of the Docker daemon {daemon_id}, \
                 which a Kubernetes controller cannot pull: build it again with `narsor-cli \
                 image build --push <registry-prefix>` and publish it"
            )))
        }
        TaskImageReference::Local { daemon_id, .. } if Some(daemon_id.as_str()) != own_daemon => {
            return Err(EnvironmentProblem::new(format!(
                "the published task image is a local image of the Docker daemon {daemon_id}, \
                 not of this controller's daemon: build it on this computer, or push it to a \
                 registry with `narsor-cli image build --push <registry-prefix>`, and publish \
                 it"
            )))
        }
        _ => {}
    }
    if kubernetes {
        if let Some(component) = record.components.iter().find(|c| !c.home.is_empty()) {
            return Err(EnvironmentProblem::new(format!(
                "task image component '{}' copies host files into HOME ('home'), which a task \
                 that runs in Kubernetes cannot do: install the files in the image or deliver \
                 them as a secret file",
                component.name
            )));
        }
    }
    if record.user != user {
        return Err(EnvironmentProblem::new(user_mismatch(record.user, user)));
    }
    let image = published_image(&record.image)?;
    let components = record
        .components
        .iter()
        .map(|component| PinnedImageComponent {
            name: component.name.clone(),
            version: component.version.clone(),
            home: component
                .home
                .iter()
                .map(|home| HomeSource {
                    from: home.from.clone(),
                    to: home.to.clone(),
                })
                .collect(),
        })
        .collect();
    Ok(Some((image, components)))
}

/// The problem of an image built for `built` that a controller runs as
/// `expected`.
fn user_mismatch(built: ImageUser, expected: ImageUser) -> String {
    format!(
        "the published task image was built for the user {built}, but this controller runs \
         tasks as {expected}: build and publish it again with `narsor-cli image build`, \
         which builds for the user this controller reports"
    )
}

/// One secret the published record declares.
struct DeclaredSecret {
    name: String,
    delivery: SecretDelivery,
    /// The component's name, `task-image` for the image's own secrets.
    tool: String,
}

/// Every secret of `record`: the image's own, then those of its components
/// in installation order. The record's validation refuses an entry
/// without exactly one delivery before this is read.
fn record_secrets(record: &TaskImageRecord) -> Vec<DeclaredSecret> {
    let declared = |secret: &TaskImageSecret, tool: &str| {
        let delivery = match (&secret.env, &secret.file) {
            (Some(env), None) => SecretDelivery::Env(env.clone()),
            (None, Some(file)) => SecretDelivery::File(file.clone()),
            _ => return None,
        };
        Some(DeclaredSecret {
            name: secret.name.clone(),
            delivery,
            tool: tool.to_string(),
        })
    };
    let image = record
        .secrets
        .iter()
        .filter_map(|secret| declared(secret, "task-image"));
    let components = record.components.iter().flat_map(|component| {
        component
            .secrets
            .iter()
            .filter_map(|secret| declared(secret, &component.name))
    });
    image.chain(components).collect()
}

/// The resources of the task of `spec`: on a controller that runs tasks in
/// images the owner's request, else the controller's default, refused above
/// its maximum; `None` on a local controller, which ignores them.
pub fn task_resources(
    spec: &TaskLaunchSpec,
    config: &EnvironmentConfig,
) -> Result<Option<ResourceProfile>, EnvironmentProblem> {
    let ControllerKind::Images {
        resources: limits, ..
    } = &config.kind
    else {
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

/// The tool packages `profile` names, pinned from the published record.
fn tools(
    record: Option<&TaskImageRecord>,
    profile: &ProfileRecord,
) -> Result<BTreeMap<String, ResolvedImage>, EnvironmentProblem> {
    let mut tools = BTreeMap::new();
    for tool in &profile.tools {
        let reference = record
            .and_then(|record| record.tools.get(tool))
            .ok_or_else(|| {
                EnvironmentProblem::new(format!(
                    "profile '{}' names tool '{tool}', which the published task image does \
                     not define",
                    profile.id
                ))
            })?;
        let resolved = resolve_image(
            &format!("the published task image's tools.{tool}"),
            &ImageSpec::pinned(reference.clone()),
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
