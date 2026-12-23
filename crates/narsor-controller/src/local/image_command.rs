//! `narsor-controller local image check | build --runtime runner|automation`:
//! the one-shot commands that run the `version` scripts, check the base and
//! build the image of one runtime on the user's computer. The CLI, the TUI and `narsor-web` start them
//! and read the result from the shared state file
//! ([`narsor_shared::task_image_state`]); they publish it themselves.
//!
//! ```text
//! check  lock → due, or a new baseline? → check against it → LastCheck
//! build  lock → versions and base digest → keep the published image, or
//!        build (+ push) → record waiting for publication
//! ```
//!
//! Each runtime has its own state, so the two never wait for each other.
//! Both commands hold the state lock for the whole run, so a second command waits
//! and then sees the fresh result. Exit codes: 0 done, 1 failure, 2 usage.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use chrono::{DateTime, Utc};
use clap::{Args, ValueEnum};
use narsor_docker::task_image::{
    self, check, definition_hash, is_ready_image, published_record, record_secrets,
    reusable_record, run_version_script_checked, sha256_hex, BuildPlace, BuildTarget,
    BuiltTaskImage, CheckInput, CheckMode, CheckOutcome, ScriptRunner, BUILT_AT_LABEL,
    DEFINITION_LABEL, MANAGED_LABEL,
};
use narsor_model::domain::runtime_catalog::{
    load_runtime_file, old_format_problem, RuntimeDefinition,
};
use narsor_model::domain::task_image_record::record_problems;
use narsor_model::domain::{ImageReference, TaskImage};
use narsor_protocol::controller::{
    reference_credentials_problem, ImageUser, PublishedTaskImage, RuntimeKind, TaskImageReference,
    TaskImageSecret,
};
use narsor_shared::catalog_paths::CatalogPaths;
use narsor_shared::config::file::value_from_text;
use narsor_shared::config::local_controller::{self, ContainerEngine};
use narsor_shared::config::{Flags, Resolved, Scope, Section, SettingKey};
use narsor_shared::task_image_state::{
    is_due, read_baseline_file, Finding, LastCheck, PendingPublication, TaskImageState,
    TaskImageStateError, TaskImageStateLock, TaskImageStateStore, EXIT_OLD_RUNTIME,
};

use super::container::docker::{DockerCli, DockerResult, DockerTransport};
use super::container::image::{controller_id, CONTROLLER_LABEL};
use super::paths::ControllerStatePaths;
use super::{current_user, state_root};
use crate::controller::ControllerError;

/// The repository name of a built task image, below the registry prefix
/// when it is pushed.
const IMAGE_NAME: &str = "narsor-task-image";

/// What the commands read from the configuration: the catalogue
/// (`controller.local.catalog`, else `server.catalog`) and the client's
/// image settings.
const IMAGE_SCOPE: Scope = Scope::new(
    &[Section::Global, Section::Controller, Section::Client],
    &[SettingKey::CatalogDir],
);

/// Says on stderr that another program holds the state lock of `runtime`.
fn say_waiting(runtime: RuntimeKind) {
    eprintln!(
        "A check or a build of {} is in progress; waiting…",
        runtime.definition_name()
    );
}

/// Where a build puts the image.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum TargetArg {
    /// This computer's Docker daemon.
    Local,
    /// A registry.
    Registry,
}

/// What `local image check` and `local image build` both read.
#[derive(Debug, Clone, Args)]
pub struct ImageSourceArgs {
    /// The state root the task image state lives below. Defaults to
    /// `$XDG_STATE_HOME/narsor`.
    #[arg(long, value_name = "DIRECTORY")]
    pub state_root: Option<PathBuf>,

    /// The runtime: `runner` for tasks, `automation` for automation
    /// scripts.
    #[arg(long, value_name = "runner|automation")]
    pub runtime: RuntimeKind,

    /// The file with the definition (default:
    /// `{catalog}/runtime/runtime-<RUNTIME>.yaml`). Its components are in
    /// `components/` next to it.
    #[arg(long, value_name = "FILE")]
    pub definition: Option<PathBuf>,

    /// The published record to compare against and replace (JSON).
    /// Defaults to the state's `baseline.json`; a missing default file is
    /// "nothing is published".
    #[arg(long, value_name = "FILE")]
    pub baseline: Option<PathBuf>,

    /// Where the image must be: in this computer's Docker (`local`) or in a
    /// registry. The published image is kept only when it is there. `--push`
    /// implies `registry`. Without both, a build is local, and a check
    /// assumes the place of the published image.
    #[arg(long, value_name = "local|registry")]
    pub target: Option<TargetArg>,

    /// The registry prefix (`registry.example/team`) of the image. A build
    /// pushes the image to it and records it by digest. Without it the
    /// record names the local image id and this Docker daemon.
    #[arg(long, value_name = "PREFIX")]
    pub push: Option<String>,

    /// The user the image gets a passwd and group entry for, `UID:GID`
    /// (default: the current user for a build, the user of the published
    /// image for a check).
    #[arg(long, value_name = "UID:GID")]
    pub user: Option<String>,

    /// The container engine of a local image: the one whose daemon is the
    /// controller's (default: `controller.local.engine`).
    #[arg(long, value_enum, value_name = "ENGINE")]
    pub engine: Option<ContainerEngine>,
}

impl ImageSourceArgs {
    fn build_target(&self) -> Result<BuildTarget, ControllerError> {
        let prefix = self.push.as_deref().map(registry_prefix).transpose()?;
        let place = match (self.target, prefix) {
            (Some(TargetArg::Local), Some(_)) => {
                return Err(ControllerError::usage(
                    "--push needs the target 'registry', not 'local'",
                ))
            }
            (Some(TargetArg::Local), None) => Some(BuildPlace::Local),
            (Some(TargetArg::Registry), prefix) => Some(BuildPlace::Registry { prefix }),
            (None, prefix @ Some(_)) => Some(BuildPlace::Registry { prefix }),
            (None, None) => None,
        };
        let user = self
            .user
            .as_deref()
            .map(|text| {
                ImageUser::parse(text).map_err(|problem| {
                    ControllerError::usage(format!("--user: {problem}, for example 1000:1000"))
                })
            })
            .transpose()?;
        Ok(BuildTarget { place, user })
    }
}

/// Arguments of `narsor-controller local image check`.
#[derive(Debug, Clone, Args)]
pub struct ImageCheckArgs {
    #[command(flatten)]
    pub source: ImageSourceArgs,

    /// "Check now": run at once, every `version` script, also a changed one
    /// of a catalog set, and accept it.
    #[arg(long)]
    pub manual: bool,

    /// How old the last check may be before a new one runs, or `off`
    /// (default: `client.image.check_interval`).
    #[arg(long, value_name = "SECS|off")]
    pub interval: Option<String>,
}

/// Arguments of `narsor-controller local image build`.
#[derive(Debug, Clone, Args)]
pub struct ImageBuildArgs {
    #[command(flatten)]
    pub source: ImageSourceArgs,
}

/// `local image check` with the `docker` CLI and the real scripts.
pub(super) fn image_check(args: &ImageCheckArgs) -> Result<(), ControllerError> {
    let root = state_root(args.source.state_root.as_deref(), None)?;
    let config = read_config()?;
    let interval = match &args.interval {
        Some(text) => value_from_text(SettingKey::ClientImageCheckInterval, text)
            .map_err(|problem| ControllerError::usage(format!("--interval: {problem}")))?
            .as_duration()
            .flatten(),
        None => config.image_check_interval(),
    };
    let request = CheckRequest {
        mode: if args.manual {
            CheckMode::Manual
        } else {
            CheckMode::Automatic
        },
        interval: interval.map(Duration::from_secs),
        target: args.source.build_target()?,
        now: Utc::now(),
    };
    let run = run_check(
        &Sources::of(&root, &args.source, &config),
        &DockerCli::new(args.source.engine.unwrap_or(config.local_engine())),
        &run_version_script_checked,
        &request,
        &mut || say_waiting(args.source.runtime),
    )?;
    println!(
        "{}",
        serde_json::json!({ "checked": run.checked, "proposal": run.state.needs_proposal() })
    );
    Ok(())
}

/// `local image build` with the `docker` CLI and the real scripts.
pub(super) fn image_build(args: &ImageBuildArgs) -> Result<(), ControllerError> {
    let root = state_root(args.source.state_root.as_deref(), None)?;
    let target = args.source.build_target()?;
    let config = read_config()?;
    let sources = Sources::of(&root, &args.source, &config);
    let request = BuildRequest {
        place: target.place.unwrap_or(BuildPlace::Local),
        user: target.user.unwrap_or_else(current_user),
        controller_id: controller_id(&ControllerStatePaths::new(&root)),
        now: Utc::now(),
    };
    let built = run_build(
        &sources,
        &DockerCli::new(args.source.engine.unwrap_or(config.local_engine())),
        &run_version_script_checked,
        &request,
        &mut || say_waiting(args.source.runtime),
    )?;
    println!(
        "{}",
        serde_json::json!({ "image": built.image, "pushed": built.pushed })
    );
    Ok(())
}

/// Where a check or a build reads the definition and the baseline, and
/// the state it writes.
#[derive(Debug, Clone)]
pub(super) struct Sources {
    pub kind: RuntimeKind,
    /// The state of the runtime.
    pub store: TaskImageStateStore,
    /// The runtime file with the definition.
    pub definition: PathBuf,
    /// Whether `--definition` named the file: it must then exist.
    pub definition_named: bool,
    /// The catalogue, for the files of catalog sets.
    pub catalog: PathBuf,
    /// The baseline file a frontend named; `None` reads the state's own.
    pub baseline: Option<PathBuf>,
}

impl Sources {
    fn of(root: &Path, args: &ImageSourceArgs, config: &Resolved) -> Self {
        let catalog = local_controller::catalog(config, Some(config.catalog_dir()))
            .unwrap_or_else(|| config.catalog_dir().to_path_buf());
        Self {
            kind: args.runtime,
            store: TaskImageStateStore::new(root, args.runtime),
            definition: (args.definition.clone())
                .unwrap_or_else(|| CatalogPaths::new(&catalog).runtime_file(args.runtime)),
            definition_named: args.definition.is_some(),
            catalog,
            baseline: args.baseline.clone(),
        }
    }

    /// The published record to compare against.
    fn baseline(&self) -> Result<Option<PublishedTaskImage>, ControllerError> {
        match &self.baseline {
            Some(file) => read_baseline_file(file),
            None => self.store.read_baseline(),
        }
        .map_err(|error| ControllerError::failure(format!("cannot read the baseline: {error}")))
    }

    /// The definition with everything it names.
    fn load(&self) -> Result<RuntimeDefinition, ControllerError> {
        load_runtime_file(&self.catalog, self.kind, &self.definition)
            .map_err(|error| ControllerError::failure(error.to_string()))
    }
}

/// One `check`.
#[derive(Debug, Clone)]
pub(super) struct CheckRequest {
    /// [`CheckMode::Manual`] also checks inside the interval.
    pub mode: CheckMode,
    /// `None`: no automatic check at all.
    pub interval: Option<Duration>,
    /// What a build would be for.
    pub target: BuildTarget,
    pub now: DateTime<Utc>,
}

/// What a `check` did.
#[derive(Debug, Clone)]
pub(super) struct CheckRun {
    /// Whether it checked; `false` when the last check was still fresh.
    pub checked: bool,
    /// The state after it.
    pub state: TaskImageState,
}

/// `check`: under the lock, compares the definition with the baseline and
/// writes the result. It skips the check while the last one is still fresh
/// and was made against the same published record: a record published
/// since then makes its proposals stale, so it checks at once. A
/// `runtime.yaml` of an older version is refused at every call.
///
/// A runtime with neither a definition file nor a published record is not in
/// use: that is no error and leaves no proposal
/// ([`TaskImageState::not_defined`]).
///
/// Only [`CheckMode::Manual`] accepts the scripts and the secrets of catalog
/// sets: a person asked for it and reads what it shows.
pub(super) fn run_check(
    sources: &Sources,
    docker: &dyn DockerTransport,
    run_script: ScriptRunner<'_>,
    request: &CheckRequest,
    waiting: &mut dyn FnMut(),
) -> Result<CheckRun, ControllerError> {
    if let Some(problem) = sources.definition.parent().and_then(old_format_problem) {
        return Err(ControllerError {
            message: problem,
            code: EXIT_OLD_RUNTIME,
        });
    }
    let lock = lock_state(&sources.store, waiting)?;
    let mut state = sources.store.read().map_err(state_error)?;
    let baseline = sources.baseline()?;
    let not_defined = baseline.is_none()
        && !sources.definition_named
        && matches!(sources.definition.try_exists(), Ok(false));
    if not_defined || state.not_defined {
        let before = state.clone();
        state.not_defined = not_defined;
        // What an earlier definition proposed is gone with it.
        state.last_check = None;
        if state != before {
            sources.store.write(&lock, &state).map_err(state_error)?;
        }
    }
    if not_defined {
        return Ok(CheckRun {
            checked: false,
            state,
        });
    }
    let last = state.last_check.as_ref();
    let due = request.mode == CheckMode::Manual
        || is_due(
            request.now,
            last.map(|check| check.checked_at),
            request.interval,
        );
    let baseline_generation = baseline.as_ref().map(|published| published.generation);
    let record_changed = last.is_some_and(|check| check.baseline_generation != baseline_generation);
    if !due && !record_changed {
        return Ok(CheckRun {
            checked: false,
            state,
        });
    }
    let definition = sources.load()?;
    let available = docker.check_available();
    let mut outcome = check_against(
        &definition,
        baseline.as_ref(),
        request.mode,
        &state,
        docker,
        &available,
        run_script,
    );
    for (component, secrets) in unaccepted_set_secrets(&definition, baseline.as_ref(), &state) {
        match request.mode {
            CheckMode::Manual => state
                .accepted_set_secrets
                .entry(component)
                .or_default()
                .extend(secrets),
            CheckMode::Automatic => outcome
                .findings
                .push(Finding::SetSecretsNotAccepted { component, secrets }),
        }
    }
    let image = &definition.image;
    let needs_no_image_build = (is_ready_image(image) && outcome.base_digest.is_some())
        || reusable_record(
            image,
            baseline.as_ref().map(|published| &published.record),
            &outcome,
            &request.target,
            docker,
            &available,
        )
        .is_some();
    state.last_check = Some(LastCheck {
        checked_at: request.now,
        baseline_generation,
        findings: outcome.findings,
        warnings: outcome.warnings,
        needs_no_image_build,
    });
    state.accepted_set_scripts.extend(outcome.newly_accepted);
    sources.store.write(&lock, &state).map_err(state_error)?;
    Ok(CheckRun {
        checked: true,
        state,
    })
}

/// One `build`.
#[derive(Debug, Clone)]
pub(super) struct BuildRequest {
    /// Where the image must be. A registry without a prefix serves only a
    /// build that pushes nothing.
    pub place: BuildPlace,
    pub user: ImageUser,
    /// The value of the controller label, so the local controller's
    /// garbage collection knows the image.
    pub controller_id: String,
    pub now: DateTime<Utc>,
}

/// What a `build` produced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct BuildSummary {
    /// The image the record names: a digest reference or a local id.
    pub image: String,
    /// Whether it was pushed.
    pub pushed: bool,
}

/// `build`: under the lock, runs the `version` scripts (a build is a
/// confirmation, so changed set scripts run and are accepted), builds the
/// image, pushes it with a prefix, and stores the record waiting for
/// publication. It keeps the published image when nothing in it changes
/// ([`reusable_record`]), and a ready image only gets its base digest: both
/// work without Docker.
///
/// A secret that a component of a catalog set asks for must be one the owner
/// accepted in a manual check: the definition names only the component, and
/// others can push a new secret into it. A build shows no secret, so it
/// accepts none.
///
/// The build replaces the last check with one without proposals: the
/// record waiting for publication answers its findings. Unknown versions
/// stay, as warnings.
pub(super) fn run_build(
    sources: &Sources,
    docker: &dyn DockerTransport,
    run_script: ScriptRunner<'_>,
    request: &BuildRequest,
    waiting: &mut dyn FnMut(),
) -> Result<BuildSummary, ControllerError> {
    let definition = sources.load()?;
    if request.place != BuildPlace::Local {
        refuse_home(&definition.image)?;
    }
    let lock = lock_state(&sources.store, waiting)?;
    let mut state = sources.store.read().map_err(state_error)?;
    let baseline = sources.baseline()?;
    refuse_unaccepted_set_secrets(&definition, baseline.as_ref(), &state)?;
    let available = docker.check_available();
    let outcome = check_against(
        &definition,
        baseline.as_ref(),
        CheckMode::Manual,
        &state,
        docker,
        &available,
        run_script,
    );
    for warning in &outcome.warnings {
        eprintln!("narsor-controller: warning: {warning}");
    }
    let mut base_digest = outcome.base_digest.clone();
    let mut versions = outcome.versions.clone();
    let reusable = reusable_record(
        &definition.image,
        baseline.as_ref().map(|published| &published.record),
        &outcome,
        &BuildTarget {
            place: Some(request.place.clone()),
            user: Some(request.user),
        },
        docker,
        &available,
    );
    let mut needs_no_image_build = true;
    let (image, pushed) = if let Some(record) = reusable {
        // What this check could not read is as it was published.
        base_digest = base_digest.or_else(|| record.base.digest.clone());
        for component in &record.components {
            if let Some(version) = &component.version {
                versions
                    .entry(component.name.clone())
                    .or_insert_with(|| version.clone());
            }
        }
        (record.image.clone(), false)
    } else if is_ready_image(&definition.image) {
        (ready_image(&definition.image, &outcome)?, false)
    } else {
        if let Err(error) = &available {
            return Err(ControllerError::failure(format!(
                "Docker is not available: {error}"
            )));
        }
        needs_no_image_build = false;
        build_image(sources, docker, &definition.image, &outcome, request)?
    };
    let summary = BuildSummary {
        image: image.as_str().unwrap_or_default().to_string(),
        pushed,
    };
    let record = published_record(
        &definition.image,
        BuiltTaskImage {
            image,
            user: request.user,
            base_digest,
            versions,
        },
    );
    let problems = record_problems(&record);
    if !problems.is_empty() {
        return Err(ControllerError::failure(format!(
            "the built image cannot be published:\n  {}",
            problems.join("\n  ")
        )));
    }
    let baseline_generation = baseline.as_ref().map(|published| published.generation);
    state.pending_publication = Some(PendingPublication {
        built_at: request.now,
        baseline_generation,
        record,
    });
    if let (true, BuildPlace::Registry { prefix }) = (pushed, &request.place) {
        state.registry_prefix = prefix.clone();
    }
    state.build_user = Some(request.user);
    state.not_defined = false;
    state.accepted_set_scripts.extend(outcome.newly_accepted);
    state.last_check = Some(LastCheck {
        checked_at: request.now,
        baseline_generation,
        findings: outcome
            .findings
            .into_iter()
            .filter(|finding| matches!(finding, Finding::ComponentUnknown { .. }))
            .collect(),
        warnings: outcome.warnings,
        needs_no_image_build,
    });
    sources.store.write(&lock, &state).map_err(state_error)?;
    Ok(summary)
}

/// The secrets that the catalog set components of `definition` ask for and
/// that need the owner's consent, by component: neither the published record
/// nor a build that waits for publication has them for this component, and
/// no manual check accepted them. Another delivery is another secret. What an
/// automatic check found is not consent: nobody may have read it.
fn unaccepted_set_secrets(
    definition: &RuntimeDefinition,
    baseline: Option<&PublishedTaskImage>,
    state: &TaskImageState,
) -> Vec<(String, Vec<TaskImageSecret>)> {
    let records = baseline
        .map(|published| &published.record)
        .into_iter()
        .chain(state.pending_publication.iter().map(|build| &build.record));
    let mut accepted: BTreeMap<&str, Vec<&TaskImageSecret>> = BTreeMap::new();
    for (component, secrets) in records
        .flat_map(|record| &record.components)
        .map(|component| (&component.name, &component.secrets))
        .chain(&state.accepted_set_secrets)
    {
        accepted.entry(component).or_default().extend(secrets);
    }
    definition
        .image
        .components
        .iter()
        .filter(|component| definition.set_components.contains(&component.name))
        .filter_map(|component| {
            let accepted = accepted.get(component.name.as_str());
            let new: Vec<_> = record_secrets(component)
                .into_iter()
                .filter(|secret| !accepted.is_some_and(|accepted| accepted.contains(&secret)))
                .collect();
            (!new.is_empty()).then(|| (component.name.clone(), new))
        })
        .collect()
}

/// Refuses the [`unaccepted_set_secrets`] and says how to accept them.
fn refuse_unaccepted_set_secrets(
    definition: &RuntimeDefinition,
    baseline: Option<&PublishedTaskImage>,
    state: &TaskImageState,
) -> Result<(), ControllerError> {
    let unaccepted: Vec<String> = unaccepted_set_secrets(definition, baseline, state)
        .into_iter()
        .flat_map(|(component, secrets)| {
            secrets
                .into_iter()
                .map(move |secret| format!("component '{component}' asks for {secret}"))
        })
        .collect();
    if unaccepted.is_empty() {
        return Ok(());
    }
    Err(ControllerError::failure(format!(
        "a catalog set asks for secrets of {} that you have not accepted yet:\n  {}\nRun \
         `narsor-cli image check --runtime {} --force`, or use Check now in the TUI or the web \
         UI, and read the changes: this accepts them. Then build again",
        definition.kind.definition_name(),
        unaccepted.join("\n  "),
        definition.kind
    )))
}

/// Compares the sealed definition with `baseline`, with the set scripts the
/// user accepted in `state`.
fn check_against(
    definition: &RuntimeDefinition,
    baseline: Option<&PublishedTaskImage>,
    mode: CheckMode,
    state: &TaskImageState,
    docker: &dyn DockerTransport,
    available: &DockerResult<String>,
    run_script: ScriptRunner<'_>,
) -> CheckOutcome {
    check(
        CheckInput {
            image: &definition.image,
            set_components: &definition.set_components,
            baseline: baseline.map(|published| &published.record),
            mode,
            accepted_set_scripts: &state.accepted_set_scripts,
        },
        docker,
        available,
        run_script,
    )
}

/// A registry image runs on another computer: a component that copies
/// host files into HOME cannot go with it.
fn refuse_home(image: &TaskImage) -> Result<(), ControllerError> {
    match image
        .components
        .iter()
        .find(|component| !component.home.is_empty())
    {
        Some(component) => Err(ControllerError::failure(format!(
            "component '{}' copies host files into HOME ('home'), but an image pushed to a \
             registry runs on another computer. Remove 'home' from the component, or build \
             for this computer's Docker (without --push)",
            component.name
        ))),
        None => Ok(()),
    }
}

/// The record reference of a [ready image](is_ready_image): its base, by
/// the digest the check read.
fn ready_image(
    image: &TaskImage,
    outcome: &CheckOutcome,
) -> Result<TaskImageReference, ControllerError> {
    let base = &image.base.reference;
    let parsed = ImageReference::parse(base)
        .map_err(|error| ControllerError::failure(format!("base {base}: {error}")))?;
    let reference = match (&parsed.digest, &outcome.base_digest) {
        (Some(_), _) => base.clone(),
        (None, Some(digest)) => format!("{}@{digest}", parsed.repository),
        (None, None) => {
            return Err(ControllerError::failure(format!(
                "cannot read the digest of the base image {base}, so there is nothing to \
                 publish; see the warnings above"
            )))
        }
    };
    Ok(TaskImageReference::Registry { reference })
}

/// Builds the image of `image` and pushes it when the request names a
/// prefix; returns the record reference and whether it was pushed.
fn build_image(
    sources: &Sources,
    docker: &dyn DockerTransport,
    image: &TaskImage,
    outcome: &CheckOutcome,
    request: &BuildRequest,
) -> Result<(TaskImageReference, bool), ControllerError> {
    let push =
        match &request.place {
            BuildPlace::Local => None,
            BuildPlace::Registry {
                prefix: Some(prefix),
            } => Some(prefix),
            BuildPlace::Registry { prefix: None } => return Err(ControllerError::usage(
                "the image must be built and pushed to a registry: name its prefix with --push, \
                 for example registry.example/team",
            )),
        };
    let base = &image.base.reference;
    let tagged = ImageReference::parse(base).is_ok_and(|parsed| parsed.digest.is_none());
    if tagged {
        // The build uses the local copy of the tag; bring it to what the
        // registry has now.
        if let Err(error) = docker.pull_image(base) {
            eprintln!(
                "narsor-controller: warning: cannot pull the base {base}, using a local copy: \
                 {error}"
            );
        }
    }
    let hash = definition_hash(image);
    let content = content_hash(
        outcome.base_digest.as_deref(),
        &task_image::build_args(&image.components, &outcome.versions),
    );
    // With the runtime: two runtimes of one definition are two images, and
    // the second build must not take the tag of the first.
    let name = format!(
        "{IMAGE_NAME}:{}-{}-{}",
        sources.kind.as_str(),
        &hash[..12],
        &content[..12]
    );
    let tag = match push {
        Some(prefix) => format!("{prefix}/{name}"),
        None => name,
    };
    let labels = BTreeMap::from([
        (MANAGED_LABEL.to_string(), "true".to_string()),
        (DEFINITION_LABEL.to_string(), hash),
        (BUILT_AT_LABEL.to_string(), request.now.to_rfc3339()),
        (CONTROLLER_LABEL.to_string(), request.controller_id.clone()),
    ]);
    let context = sources
        .store
        .paths()
        .dir()
        .join(format!("build-{}", uuid::Uuid::new_v4().simple()));
    let info = task_image::build(
        docker,
        &context,
        image,
        request.user.into(),
        &outcome.versions,
        tag.clone(),
        labels,
    )
    .map_err(ControllerError::failure)?;
    match push {
        Some(prefix) => {
            let reference = docker.push_image(&tag).map_err(|error| {
                ControllerError::failure(format!(
                    "cannot push {tag} to {prefix}: {error}. Log in to the registry with \
                     `docker login` and build again"
                ))
            })?;
            Ok((TaskImageReference::Registry { reference }, true))
        }
        None => {
            let daemon_id = docker.daemon_id().map_err(|error| {
                ControllerError::failure(format!("cannot read the Docker daemon id: {error}"))
            })?;
            Ok((
                TaskImageReference::Local {
                    id: info.id,
                    daemon_id,
                },
                false,
            ))
        }
    }
}

/// The sha256 (hex) over the base digest and the build arguments: the
/// content part of the tag.
fn content_hash(base_digest: Option<&str>, build_args: &[(String, String)]) -> String {
    let mut content = base_digest.unwrap_or_default().as_bytes().to_vec();
    for (key, value) in build_args {
        for part in [key, value] {
            content.push(0);
            content.extend_from_slice(part.as_bytes());
        }
    }
    sha256_hex(content)
}

/// Takes the state lock; when another program holds it, calls `waiting`
/// once and waits.
fn lock_state(
    store: &TaskImageStateStore,
    waiting: &mut dyn FnMut(),
) -> Result<TaskImageStateLock, ControllerError> {
    if let Some(lock) = store.try_lock().map_err(state_error)? {
        return Ok(lock);
    }
    waiting();
    store.lock().map_err(state_error)
}

fn state_error(error: TaskImageStateError) -> ControllerError {
    ControllerError::failure(format!("task image state: {error}"))
}

/// The container engine the configuration names, for
/// `local docker check`.
pub(super) fn configured_engine() -> Result<ContainerEngine, ControllerError> {
    Ok(read_config()?.local_engine())
}

/// The configuration the commands read, from the usual search.
fn read_config() -> Result<Resolved, ControllerError> {
    let environment = narsor_shared::config::resolve::environment_from_process();
    let resolved = narsor_shared::config::resolve(&Flags::default(), &environment, IMAGE_SCOPE);
    if !resolved.is_ok() {
        let errors: Vec<String> = resolved.errors().iter().map(ToString::to_string).collect();
        return Err(ControllerError::usage(errors.join("\n")));
    }
    Ok(resolved)
}

/// `--push`: a lower-case registry and path without credentials, which
/// makes an image reference with the image name.
fn registry_prefix(text: &str) -> Result<String, ControllerError> {
    let prefix = text.trim().trim_end_matches('/');
    if let Some(problem) = reference_credentials_problem(prefix) {
        return Err(ControllerError::usage(format!("--push: {problem}")));
    }
    let probe = format!("{prefix}/{IMAGE_NAME}:probe");
    match ImageReference::parse(&probe) {
        Ok(_) if !prefix.is_empty() && prefix == prefix.to_lowercase() => Ok(prefix.to_string()),
        Ok(_) => Err(ControllerError::usage(format!(
            "--push {prefix:?} must be a lower-case registry and path, for example \
             registry.example/team"
        ))),
        Err(error) => Err(ControllerError::usage(format!(
            "--push {prefix:?} is not a registry prefix: {error}"
        ))),
    }
}

#[cfg(test)]
mod tests;
