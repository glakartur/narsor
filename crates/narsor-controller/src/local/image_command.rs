//! `narsor-controller local image check | build`: the one-shot commands that
//! run the `version` scripts, check the base and build the task image on
//! the user's computer (U3). The CLI, the TUI and `narsor-web` start them
//! and read the result from the shared state file
//! ([`narsor_shared::task_image_state`]); they publish it themselves.
//!
//! ```text
//! check  lock → due? → check against the baseline → LastCheck
//! build  lock → versions and base digest → build (+ push) → record
//!        waiting for publication
//! ```
//!
//! Both hold the state lock for the whole run, so a second command waits
//! and then sees the fresh result. Exit codes: 0 done, 1 failure, 2 usage.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use chrono::{DateTime, Utc};
use clap::Args;
use narsor_docker::task_image::{
    self, check, definition_hash, published_record, run_version_script_checked, BuiltTaskImage,
    CheckInput, CheckMode, CheckOutcome, ScriptRunner, BUILT_AT_LABEL, DEFINITION_LABEL,
    MANAGED_LABEL,
};
use narsor_model::domain::runtime_catalog::RuntimeCatalog;
use narsor_model::domain::task_image_record::record_problems;
use narsor_model::domain::{ImageReference, ImageSpec, TaskImage};
use narsor_protocol::controller::{
    reference_credentials_problem, ImageUser, PublishedTaskImage, TaskImageReference,
};
use narsor_shared::catalog_paths::CatalogPaths;
use narsor_shared::config::local_controller;
use narsor_shared::config::settings::IMAGE_CHECK_OFF;
use narsor_shared::config::{Flags, Resolved, Scope, Section, SettingKey, NO_LIMIT};
use narsor_shared::task_image_state::{
    is_due, read_baseline_file, Finding, LastCheck, PendingPublication, TaskImageState,
    TaskImageStateError, TaskImageStateLock, TaskImageStateStore,
};
use sha2::{Digest as _, Sha256};

use super::container::docker::{DockerCli, DockerTransport};
use super::container::image::{controller_id, CONTROLLER_LABEL};
use super::paths::ControllerStatePaths;
use super::state_root;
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

/// What the stderr line says while another program holds the state lock.
const WAITING: &str = "A task image check is in progress; waiting…";

/// Arguments of `narsor-controller local image check`.
#[derive(Debug, Clone, Args)]
pub struct ImageCheckArgs {
    /// The state root the task image state lives below. Defaults to
    /// `$XDG_STATE_HOME/narsor`.
    #[arg(long, value_name = "DIRECTORY")]
    pub state_root: Option<PathBuf>,

    /// Refused: replaced by `--state-root`.
    #[arg(long, hide = true, value_name = "FILE")]
    pub credential_file: Option<PathBuf>,

    /// Check even when the last check is younger than the interval.
    #[arg(long)]
    pub force: bool,

    /// "Check now": run every `version` script, also a changed one of a
    /// catalog set, and accept it. Implies `--force`.
    #[arg(long)]
    pub manual: bool,

    /// The published record to compare against (JSON). Defaults to the
    /// state's `baseline.json`; a missing default file is "nothing is
    /// published".
    #[arg(long, value_name = "FILE")]
    pub baseline: Option<PathBuf>,

    /// The runtime.yaml to check (default: `{catalog}/runtime/runtime.yaml`).
    #[arg(long, value_name = "FILE")]
    pub runtime: Option<PathBuf>,

    /// How old the last check may be before a new one runs, or `off`
    /// (default: `client.image.check_interval`).
    #[arg(long, value_name = "SECS|off")]
    pub interval: Option<String>,
}

/// Arguments of `narsor-controller local image build`.
#[derive(Debug, Clone, Args)]
pub struct ImageBuildArgs {
    /// The state root the task image state lives below. Defaults to
    /// `$XDG_STATE_HOME/narsor`.
    #[arg(long, value_name = "DIRECTORY")]
    pub state_root: Option<PathBuf>,

    /// Refused: replaced by `--state-root`.
    #[arg(long, hide = true, value_name = "FILE")]
    pub credential_file: Option<PathBuf>,

    /// Push the image to this registry prefix (`registry.example/team`)
    /// and record it by digest. Without it the record names the local
    /// image id and this Docker daemon.
    #[arg(long, value_name = "PREFIX")]
    pub push: Option<String>,

    /// The task user the image gets a passwd and group entry for,
    /// `UID:GID` (default: the current user).
    #[arg(long, value_name = "UID:GID")]
    pub user: Option<String>,

    /// The runtime.yaml to build (default: `{catalog}/runtime/runtime.yaml`).
    #[arg(long, value_name = "FILE")]
    pub runtime: Option<PathBuf>,

    /// The published record the build replaces (JSON). Defaults to the
    /// state's `baseline.json`.
    #[arg(long, value_name = "FILE")]
    pub baseline: Option<PathBuf>,
}

/// `local image check` with the `docker` CLI and the real scripts.
pub(super) fn image_check(args: &ImageCheckArgs) -> Result<(), ControllerError> {
    let root = state_root(args.state_root.as_deref(), args.credential_file.as_deref())?;
    let config = read_config()?;
    let interval = match &args.interval {
        Some(text) => parse_interval(text)?,
        None => config.image_check_interval().map(Duration::from_secs),
    };
    let sources = Sources::of(&root, &config, args.runtime.clone(), args.baseline.clone());
    let request = CheckRequest {
        mode: if args.manual {
            CheckMode::Manual
        } else {
            CheckMode::Automatic
        },
        force: args.force || args.manual,
        interval,
        now: Utc::now(),
    };
    let run = run_check(
        &sources,
        &DockerCli::default(),
        &run_version_script_checked,
        &request,
        &mut || eprintln!("{WAITING}"),
    )?;
    println!(
        "{}",
        serde_json::json!({ "checked": run.checked, "proposal": run.state.needs_proposal() })
    );
    Ok(())
}

/// `local image build` with the `docker` CLI and the real scripts.
pub(super) fn image_build(args: &ImageBuildArgs) -> Result<(), ControllerError> {
    let root = state_root(args.state_root.as_deref(), args.credential_file.as_deref())?;
    let user = match &args.user {
        Some(text) => ImageUser::parse(text).map_err(|problem| {
            ControllerError::usage(format!("--user: {problem}, for example 1000:1000"))
        })?,
        None => current_user(),
    };
    let push = args.push.as_deref().map(registry_prefix).transpose()?;
    let config = read_config()?;
    let sources = Sources::of(&root, &config, args.runtime.clone(), args.baseline.clone());
    let request = BuildRequest {
        push,
        user,
        controller_id: controller_id(&ControllerStatePaths::new(&root)),
        now: Utc::now(),
    };
    let built = run_build(
        &sources,
        &DockerCli::default(),
        &run_version_script_checked,
        &request,
        &mut || eprintln!("{WAITING}"),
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
    pub store: TaskImageStateStore,
    /// The `runtime.yaml` with the definition.
    pub runtime: PathBuf,
    /// The catalogue, for the files of catalog sets.
    pub catalog: PathBuf,
    /// The baseline file a frontend named; `None` reads the state's own.
    pub baseline: Option<PathBuf>,
}

impl Sources {
    fn of(
        root: &Path,
        config: &Resolved,
        runtime: Option<PathBuf>,
        baseline: Option<PathBuf>,
    ) -> Self {
        let catalog = local_controller::catalog(config, Some(config.catalog_dir()))
            .unwrap_or_else(|| config.catalog_dir().to_path_buf());
        Self {
            store: TaskImageStateStore::new(root),
            runtime: runtime.unwrap_or_else(|| catalog.join("runtime").join("runtime.yaml")),
            catalog,
            baseline,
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

    /// The sealed definition of `runtime.yaml`, with what the check needs
    /// beside it.
    fn definition(&self) -> Result<Definition, ControllerError> {
        let file = &self.runtime;
        let unusable = |problems: Vec<String>| {
            ControllerError::failure(format!(
                "{} is not usable:\n  {}",
                file.display(),
                problems.join("\n  ")
            ))
        };
        let text = fs::read_to_string(file).map_err(|error| {
            ControllerError::failure(format!("cannot read {}: {error}", file.display()))
        })?;
        let runtime: RuntimeCatalog =
            serde_yaml::from_str(&text).map_err(|error| unusable(vec![error.to_string()]))?;
        let problems = runtime.problems();
        if !problems.is_empty() {
            return Err(unusable(problems));
        }
        let Some(config) = &runtime.task_image else {
            return Err(ControllerError::failure(format!(
                "{} defines no task_image: there is nothing to check or build",
                file.display()
            )));
        };
        let script_dir = file.parent().unwrap_or(Path::new("."));
        let sets_dir = CatalogPaths::new(&self.catalog).sets_dir();
        let image = config.seal(script_dir, Some(&sets_dir)).map_err(unusable)?;
        Ok(Definition {
            image,
            set_scripts: config.set_version_scripts(),
            tools: runtime.tools,
        })
    }
}

/// A sealed definition and what `runtime.yaml` says beside it.
struct Definition {
    image: TaskImage,
    /// The components whose `version` script comes from a catalog set.
    set_scripts: BTreeSet<String>,
    /// The tool package images, by tool name.
    tools: BTreeMap<String, ImageSpec>,
}

/// One `check`.
#[derive(Debug, Clone)]
pub(super) struct CheckRequest {
    pub mode: CheckMode,
    /// Check even inside the interval.
    pub force: bool,
    /// `None`: no automatic check at all.
    pub interval: Option<Duration>,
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

/// `check`: under the lock, unless the last check is still fresh, compares
/// the definition with the baseline and writes the result.
pub(super) fn run_check(
    sources: &Sources,
    docker: &dyn DockerTransport,
    run_script: ScriptRunner<'_>,
    request: &CheckRequest,
    waiting: &mut dyn FnMut(),
) -> Result<CheckRun, ControllerError> {
    let lock = lock_state(&sources.store, waiting)?;
    let mut state = sources.store.read().map_err(state_error)?;
    let last = state.last_check.as_ref().map(|check| check.checked_at);
    if !request.force && !is_due(request.now, last, request.interval) {
        return Ok(CheckRun {
            checked: false,
            state,
        });
    }
    let definition = sources.definition()?;
    let baseline = sources.baseline()?;
    let outcome = check(
        CheckInput {
            image: &definition.image,
            set_scripts: &definition.set_scripts,
            baseline: baseline.as_ref().map(|published| &published.record),
            mode: request.mode,
            accepted_set_scripts: &state.accepted_set_scripts,
        },
        docker,
        run_script,
    );
    state.last_check = Some(LastCheck {
        checked_at: request.now,
        baseline_generation: baseline.as_ref().map(|published| published.generation),
        findings: outcome.findings,
        warnings: outcome.warnings,
    });
    state.accepted_set_scripts.extend(outcome.newly_accepted);
    write_state(&sources.store, &lock, &state)?;
    Ok(CheckRun {
        checked: true,
        state,
    })
}

/// One `build`.
#[derive(Debug, Clone)]
pub(super) struct BuildRequest {
    /// The registry prefix to push to, checked; `None` keeps the image
    /// local.
    pub push: Option<String>,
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
/// image (a ready image only gets its base digest), pushes it with a
/// prefix, and stores the record waiting for publication.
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
    let definition = sources.definition()?;
    if request.push.is_some() {
        refuse_home(&definition.image)?;
    }
    docker
        .check_available()
        .map_err(|error| ControllerError::failure(format!("Docker is not available: {error}")))?;
    let lock = lock_state(&sources.store, waiting)?;
    let mut state = sources.store.read().map_err(state_error)?;
    let baseline = sources.baseline()?;
    let outcome = check(
        CheckInput {
            image: &definition.image,
            set_scripts: &definition.set_scripts,
            baseline: baseline.as_ref().map(|published| &published.record),
            mode: CheckMode::Manual,
            accepted_set_scripts: &state.accepted_set_scripts,
        },
        docker,
        run_script,
    );
    for warning in &outcome.warnings {
        eprintln!("narsor-controller: warning: {warning}");
    }
    let (image, pushed) = if definition.image.components.is_empty() {
        (ready_image(&definition.image, &outcome)?, false)
    } else {
        build_image(sources, docker, &definition.image, &outcome, request)?
    };
    let summary = BuildSummary {
        image: match &image {
            TaskImageReference::Registry { reference } => reference.clone(),
            TaskImageReference::Local { id, .. } => id.clone(),
            TaskImageReference::Unrecognized => String::new(),
        },
        pushed,
    };
    let record = published_record(
        &definition.image,
        BuiltTaskImage {
            image,
            user: request.user,
            base_digest: outcome.base_digest.clone(),
            versions: outcome.versions.clone(),
            tools: tool_references(&definition.tools, docker)?,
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
    if pushed {
        state.registry_prefix = request.push.clone();
    }
    state.build_user = Some(request.user);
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
    });
    write_state(&sources.store, &lock, &state)?;
    Ok(summary)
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
             without --push for this computer's Docker",
            component.name
        ))),
        None => Ok(()),
    }
}

/// The record reference of a ready image (no components): its base, by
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
    let name = format!("{IMAGE_NAME}:{}-{}", &hash[..12], &content[..12]);
    let tag = match &request.push {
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
    .map_err(|failure| ControllerError::failure(failure.message))?;
    match &request.push {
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

/// The tool package images by digest: a reference that names one stays,
/// a tag is resolved in its registry.
fn tool_references(
    tools: &BTreeMap<String, ImageSpec>,
    docker: &dyn DockerTransport,
) -> Result<BTreeMap<String, String>, ControllerError> {
    tools
        .iter()
        .map(|(name, spec)| {
            let reference = &spec.reference;
            let parsed = ImageReference::parse(reference)
                .map_err(|error| ControllerError::failure(format!("tools.{name}: {error}")))?;
            if parsed.digest.is_some() {
                return Ok((name.clone(), reference.clone()));
            }
            let digest = docker.registry_digest(reference).map_err(|error| {
                ControllerError::failure(format!(
                    "tools.{name}: cannot read the digest of {reference}: {error}"
                ))
            })?;
            Ok((name.clone(), format!("{}@{digest}", parsed.repository)))
        })
        .collect()
}

/// The sha256 (hex) over the base digest and the build arguments: the
/// content part of the tag.
fn content_hash(base_digest: Option<&str>, build_args: &[(String, String)]) -> String {
    let mut content = Sha256::new();
    content.update(base_digest.unwrap_or_default());
    for (key, value) in build_args {
        content.update([0]);
        content.update(key);
        content.update([0]);
        content.update(value);
    }
    content
        .finalize()
        .iter()
        .fold(String::new(), |mut text, byte| {
            let _ = write!(text, "{byte:02x}");
            text
        })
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

fn write_state(
    store: &TaskImageStateStore,
    lock: &TaskImageStateLock,
    state: &TaskImageState,
) -> Result<(), ControllerError> {
    store.write(lock, state).map_err(state_error)
}

fn state_error(error: TaskImageStateError) -> ControllerError {
    ControllerError::failure(format!("task image state: {error}"))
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

/// `--interval`: a duration (`3600`, `24h`), or `off` for no automatic
/// check.
fn parse_interval(text: &str) -> Result<Option<Duration>, ControllerError> {
    let written = text.trim();
    if written.eq_ignore_ascii_case(IMAGE_CHECK_OFF) || written.eq_ignore_ascii_case(NO_LIMIT) {
        return Ok(None);
    }
    narsor_shared::config::duration::parse_duration(written)
        .map(|seconds| Some(Duration::from_secs(seconds)))
        .map_err(|error| {
            ControllerError::usage(format!("--interval: {error}; or '{IMAGE_CHECK_OFF}'"))
        })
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

/// The user this command runs as.
fn current_user() -> ImageUser {
    // SAFETY: `getuid` and `getgid` take nothing and cannot fail.
    let (uid, gid) = unsafe { (libc::getuid(), libc::getgid()) };
    ImageUser { uid, gid }
}

#[cfg(test)]
mod tests;
