//! The images of an approval, made by Docker or Podman of this computer.
//!
//! ```text
//! controller on an engine of this computer -> that engine, image by its id
//! any other controller                     -> client.image.engine, or the
//!                                             engine that is ready, and a
//!                                             push below client.image.registry
//! ```
//!
//! - A build reads only the staged catalogue: the scripts come from the
//!   definition that was read from it, the build context is a new directory
//!   with nothing else in it, and a `version` script runs in the folder of its
//!   component there.
//! - A script of a component that is not in [`Work::may_run`] never runs.
//! - Every program leads a process group and ends on a cancel with all of it.
//! - No text that leaves this module has the credentials of a URL in it. The
//!   login to a registry is the business of the engine: Narsor reads none.

use std::cell::OnceCell;
use std::collections::BTreeMap;
use std::sync::{mpsc, Arc};

use chrono::Utc;
use narsor_catalog::git::command::redact_credentials;
use narsor_docker::docker::{DockerCli, DockerError, DockerTransport};
use narsor_docker::task_image::{
    self, check_definition, definition_hash, is_ready_image, published_record, run_version_script,
    BuiltTaskImage, ScriptError, ScriptRun, BUILT_AT_LABEL, DEFINITION_LABEL, INSTANCE_LABEL,
    MANAGED_LABEL, VERSION_OUTPUT_CAP, VERSION_SCRIPT_TIMEOUT,
};
use narsor_model::domain::catalog_set::OWNER_ORIGIN;
use narsor_model::domain::task_image_record::record_problems;
use narsor_model::domain::{ImageReference, TaskImage, TaskImageComponent};
use narsor_protocol::controller::{
    reference_credentials_problem, ImageCapability, ImageUser, RuntimeKey, RuntimeKind,
    TaskImageRecord, TaskImageReference,
};
use narsor_shared::cancel::CancelToken;
use narsor_shared::catalog_paths::CatalogPaths;
use narsor_shared::config::local_controller::ContainerEngine;
use narsor_shared::config::Resolved;

/// `<repository of the kind>:<origin>-<hash12>-<id12>`. The origin is the set
/// prefix or `local`; the repository already says the kind.
fn image_name(key: &RuntimeKey, hash: &str, id: &str) -> String {
    format!(
        "{}:{}-{}-{}",
        repository_name(key.kind()),
        key.set().unwrap_or(OWNER_ORIGIN),
        &hash[..12],
        &id[..12]
    )
}

use super::{Built, EngineError, ImageEngine, RuntimeWork, Upstream, Work};

/// The repository name of a runner image, below the registry prefix when it
/// is pushed.
const RUNNER_IMAGE_NAME: &str = "narsor-runner-image";
/// The repository name of an automation image.
const AUTOMATION_IMAGE_NAME: &str = "narsor-automation-image";

/// The repository name of the images of a runtime kind. A set's runtime goes
/// to the repository of its kind.
fn repository_name(kind: RuntimeKind) -> &'static str {
    match kind {
        RuntimeKind::Runner => RUNNER_IMAGE_NAME,
        RuntimeKind::Automation => AUTOMATION_IMAGE_NAME,
    }
}

/// What the owner sets about the builds of this computer.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EngineSettings {
    /// The engine of a build for a registry (`client.image.engine`); `None`:
    /// the one that is ready.
    pub engine: Option<ContainerEngine>,
    /// Where such an image is pushed (`client.image.registry`), for example
    /// `registry.example/team`; `None`: where the last one of the instance
    /// was pushed.
    pub registry: Option<String>,
}

impl EngineSettings {
    pub fn of(config: &Resolved) -> Self {
        Self {
            engine: config.image_engine(),
            registry: config.image_registry().map(str::to_string),
        }
    }
}

/// Opens an engine for one piece of work. The token stops its calls, and the
/// sender takes the lines that they write.
pub type Connect = Arc<
    dyn Fn(ContainerEngine, CancelToken, mpsc::Sender<String>) -> Arc<dyn DockerTransport>
        + Send
        + Sync,
>;

/// The [`ImageEngine`] of this computer.
pub struct LocalEngine {
    settings: EngineSettings,
    connect: Connect,
}

impl LocalEngine {
    /// Builds with the `docker` or `podman` command on `PATH`.
    pub fn new(settings: EngineSettings) -> Self {
        let connect = |engine, cancel, output| -> Arc<dyn DockerTransport> {
            Arc::new(DockerCli::for_client(engine, cancel, output))
        };
        Self::with_connect(settings, Arc::new(connect))
    }

    /// Builds with what `connect` opens, for a test.
    pub fn with_connect(settings: EngineSettings, connect: Connect) -> Self {
        Self { settings, connect }
    }

    /// Runs `work` in a [`Session`], whose lines go to the output of `work`.
    /// It runs on this thread, which the programs that it starts are tied to.
    fn session<T>(
        &self,
        work: &Work<'_>,
        run: impl FnOnce(&Session<'_>) -> Result<T, EngineError>,
    ) -> Result<T, EngineError> {
        let (lines, written) = mpsc::channel::<String>();
        std::thread::scope(|scope| {
            scope.spawn(move || {
                for line in written {
                    (work.output)(&redact_credentials(&line));
                }
            });
            let session = Session {
                engine: self,
                work,
                lines,
                opened: OnceCell::new(),
            };
            let result = run(&session);
            // Whatever a stopped program made of its end: it was the cancel.
            if work.cancel.is_cancelled() {
                return Err(EngineError::Cancelled);
            }
            result.map_err(|error| match error {
                EngineError::Failed(why) => EngineError::Failed(redact_credentials(&why)),
                EngineError::Cancelled => EngineError::Cancelled,
            })
        })
    }
}

impl ImageEngine for LocalEngine {
    fn is_gone(&self, record: &TaskImageRecord, cancel: &CancelToken) -> bool {
        let TaskImageReference::Local { id, daemon_id } = &record.image else {
            return false;
        };
        let engine = ContainerEngine::of_daemon_id(daemon_id);
        // The calls below write no output.
        let docker = (self.connect)(engine, cancel.clone(), mpsc::channel().0);
        // An image that is there answers the question alone. A missing one can
        // also mean that this is another daemon.
        matches!(docker.inspect_image(id), Ok(None))
            && docker.daemon_id().is_ok_and(|here| here == *daemon_id)
    }

    fn upstream(&self, work: &Work<'_>) -> Result<BTreeMap<RuntimeKey, Upstream>, EngineError> {
        self.session(work, |session| {
            work.runtimes
                .iter()
                .map(|runtime| Ok((runtime.definition.key.clone(), session.upstream(runtime)?)))
                .collect()
        })
    }

    fn build(&self, work: &Work<'_>) -> Result<Built, EngineError> {
        self.session(work, |session| {
            // What makes every build useless is found before a script runs.
            let mut registry_prefix = None;
            for runtime in &work.runtimes {
                let image = &runtime.definition.image;
                check_definition(image).map_err(EngineError::Failed)?;
                session.check_agreed(image)?;
                if !is_ready_image(image) {
                    registry_prefix = session.push_prefix()?;
                }
            }
            let mut images = BTreeMap::new();
            for runtime in &work.runtimes {
                let record = session.build(runtime, registry_prefix.as_deref())?;
                images.insert(runtime.definition.key.clone(), record);
            }
            Ok(Built {
                images,
                registry_prefix,
            })
        })
    }
}

/// One piece of work.
struct Session<'a> {
    engine: &'a LocalEngine,
    work: &'a Work<'a>,
    lines: mpsc::Sender<String>,
    opened: OnceCell<Opened>,
}

/// The container engine of a session.
struct Opened {
    docker: Arc<dyn DockerTransport>,
    engine: ContainerEngine,
    /// The daemon of the controller, when it is an engine of this computer.
    daemon_id: Option<String>,
    /// Why the image needs a registry, when it does.
    needs_registry: String,
}

/// What a `version` script said.
enum Version {
    Known(String),
    /// Nothing: the component has no version.
    Empty,
    Unknown(String),
}

impl Session<'_> {
    fn say(&self, line: impl Into<String>) {
        // The receiver lives as long as the session.
        let _ = self.lines.send(line.into());
    }

    fn connect(&self, engine: ContainerEngine) -> Arc<dyn DockerTransport> {
        (self.engine.connect)(engine, self.work.cancel.clone(), self.lines.clone())
    }

    /// Refuses a script that the owner has not agreed to run here.
    fn check_agreed(&self, image: &TaskImage) -> Result<(), EngineError> {
        let refused = image
            .components
            .iter()
            .filter(|component| component.install.is_some() || component.version.is_some())
            .find(|component| !self.work.may_run.contains(&component.name));
        match refused {
            Some(component) => Err(EngineError::Failed(format!(
                "the scripts of the component '{}' wait for your consent",
                component.name
            ))),
            None => Ok(()),
        }
    }

    fn opened(&self) -> Result<&Opened, EngineError> {
        if let Some(opened) = self.opened.get() {
            return Ok(opened);
        }
        let opened = self.open()?;
        Ok(self.opened.get_or_init(|| opened))
    }

    fn open(&self) -> Result<Opened, EngineError> {
        let mut needs_registry = "the controller of the instance runs images from a registry";
        if let ImageCapability::Docker { daemon_id, .. } = self.work.target {
            let engine = ContainerEngine::of_daemon_id(daemon_id);
            let docker = self.connect(engine);
            match docker.daemon_id() {
                Ok(here) if here == *daemon_id => {
                    return Ok(Opened {
                        docker,
                        engine,
                        daemon_id: Some(here),
                        needs_registry: String::new(),
                    })
                }
                Err(DockerError::Cancelled) => return Err(EngineError::Cancelled),
                Ok(_) | Err(DockerError::NotInstalled(_)) => {
                    needs_registry =
                        "the controller of the instance uses a container engine that is not on \
                         this computer";
                }
                // It can be the right one, and an image in another engine
                // would go through a registry without need.
                Err(error) => {
                    return Err(EngineError::Failed(format!(
                        "cannot tell whether {engine} on this computer is the container engine \
                         of the controller: {}",
                        problem(&error),
                        engine = engine.as_str()
                    )))
                }
            }
        }
        let (docker, engine) = self.engine_for_registry()?;
        Ok(Opened {
            docker,
            engine,
            daemon_id: None,
            needs_registry: needs_registry.to_string(),
        })
    }

    /// The engine of the setting, else the one that is ready, Docker first.
    fn engine_for_registry(
        &self,
    ) -> Result<(Arc<dyn DockerTransport>, ContainerEngine), EngineError> {
        let candidates = match self.engine.settings.engine {
            Some(engine) => vec![engine],
            None => vec![ContainerEngine::Docker, ContainerEngine::Podman],
        };
        let mut problems = Vec::new();
        for engine in candidates {
            let docker = self.connect(engine);
            match docker.check_available() {
                Ok(_) => return Ok((docker, engine)),
                Err(DockerError::Cancelled) => return Err(EngineError::Cancelled),
                Err(error) => problems.push(format!("{}: {}", engine.as_str(), problem(&error))),
            }
        }
        Err(EngineError::Failed(format!(
            "no container engine of this computer can build the images. {}",
            problems.join(". ")
        )))
    }

    /// Where the images are pushed; `None`: they stay in the engine of the
    /// controller. What the owner set wins over what was used last.
    fn push_prefix(&self) -> Result<Option<String>, EngineError> {
        let opened = self.opened()?;
        if opened.daemon_id.is_some() {
            return Ok(None);
        }
        let set = self.engine.settings.registry.as_ref();
        let Some(prefix) = set.or(self.work.registry_prefix.as_ref()) else {
            return Err(EngineError::Failed(format!(
                "the images must be pushed to a registry, because {}, and no registry is known. \
                 Set client.image.registry, for example to registry.example/team, and approve \
                 again",
                opened.needs_registry
            )));
        };
        registry_prefix(prefix).map(Some)
    }

    fn upstream(&self, runtime: &RuntimeWork) -> Result<Upstream, EngineError> {
        let mut found = Upstream::default();
        let Some(approved) = &runtime.approved else {
            return Ok(found);
        };
        let image = &runtime.definition.image;
        for component in &image.components {
            // The client reports the ones that wait for a consent.
            if component.version.is_none() || !self.work.may_run.contains(&component.name) {
                continue;
            }
            let name = &component.name;
            let before = approved
                .components
                .iter()
                .find(|built| built.name == *name)
                .and_then(|built| built.version.as_deref());
            match self.version(component)? {
                Version::Known(now) if before != Some(now.as_str()) => {
                    let before = before.unwrap_or("an unknown version");
                    found.changes.push(format!("{name}: {before} -> {now}"));
                }
                Version::Known(_) => {}
                Version::Empty if before.is_none() => {}
                Version::Empty => found
                    .unread
                    .push(unread(name, "its version script printed nothing")),
                Version::Unknown(why) => found.unread.push(unread(name, &why)),
            }
        }
        let base = &image.base.reference;
        if pinned_digest(base).is_none() {
            match self.base_digest(base)? {
                Ok(now) => match approved.base.digest.as_deref() {
                    Some(before) if before == now => {}
                    before => found.changes.push(format!(
                        "base {base}: {} -> {}",
                        before.map_or("an unknown digest", short_digest),
                        short_digest(&now)
                    )),
                },
                Err(why) => found.unread.push(format!(
                    "new versions of the base image {base} cannot be read: {why}"
                )),
            }
        }
        Ok(found)
    }

    /// The digest that the tag `base` has in its registry, or why it cannot
    /// be read.
    fn base_digest(&self, base: &str) -> Result<Result<String, String>, EngineError> {
        let opened = match self.opened() {
            Ok(opened) => opened,
            Err(EngineError::Failed(why)) => return Ok(Err(why)),
            Err(EngineError::Cancelled) => return Err(EngineError::Cancelled),
        };
        match opened.docker.registry_digest(base) {
            Ok(digest) => Ok(Ok(digest)),
            Err(DockerError::Cancelled) => Err(EngineError::Cancelled),
            Err(error) => Ok(Err(problem(&error))),
        }
    }

    /// Runs the `version` script of `component`, which the owner agreed to.
    fn version(&self, component: &TaskImageComponent) -> Result<Version, EngineError> {
        let Some(script) = &component.version else {
            return Ok(Version::Empty);
        };
        let dir = CatalogPaths::new(self.work.catalogue).component_dir(&component.name);
        let run = ScriptRun {
            dir: Some(&dir),
            timeout: VERSION_SCRIPT_TIMEOUT,
            cap: VERSION_OUTPUT_CAP,
            cancel: &self.work.cancel,
        };
        Ok(match run_version_script(script, &run) {
            Ok(output) if output.is_empty() => Version::Empty,
            Ok(output) if output.chars().any(char::is_control) => {
                Version::Unknown("its version script printed more than one line".to_string())
            }
            Ok(output) => Version::Known(output),
            Err(ScriptError::Cancelled) => return Err(EngineError::Cancelled),
            Err(error) => Version::Unknown(format!("its version script {error}")),
        })
    }

    fn build(
        &self,
        runtime: &RuntimeWork,
        push: Option<&str>,
    ) -> Result<TaskImageRecord, EngineError> {
        let key = &runtime.definition.key;
        let image = &runtime.definition.image;
        let user = self.work.target.image_user().ok_or_else(|| {
            EngineError::Failed("the controller of the instance runs no images".to_string())
        })?;
        let mut versions = BTreeMap::new();
        for component in &image.components {
            match self.version(component)? {
                Version::Known(version) => {
                    self.say(format!("{}: version {version}", component.name));
                    versions.insert(component.name.clone(), version);
                }
                Version::Empty => {}
                Version::Unknown(why) => {
                    self.say(format!("Warning: {}", unread(&component.name, &why)))
                }
            }
        }
        let base = &image.base.reference;
        let base_digest = match pinned_digest(base) {
            Some(digest) => Ok(digest),
            None => self.base_digest(base)?,
        };
        let (reference, base_digest) = if is_ready_image(image) {
            let digest = base_digest.map_err(|why| {
                EngineError::Failed(format!(
                    "{key} is the image {base} as it is, and its digest cannot be read: {why}"
                ))
            })?;
            (ready_image(base, &digest)?, Some(digest))
        } else {
            if let Err(why) = &base_digest {
                self.say(format!(
                    "Warning: the digest of the base image {base} cannot be read: {why}"
                ));
            }
            let reference = self.build_image(key, image, user, &versions, push)?;
            (reference, base_digest.ok())
        };
        let record = published_record(
            image,
            BuiltTaskImage {
                image: reference,
                user,
                base_digest,
                versions,
            },
        );
        let problems = record_problems(&record);
        if !problems.is_empty() {
            return Err(EngineError::Failed(format!(
                "the image of {key} cannot be approved: {}",
                problems.join("; ")
            )));
        }
        Ok(record)
    }

    /// Builds the image, and pushes it below `push`.
    fn build_image(
        &self,
        key: &RuntimeKey,
        image: &TaskImage,
        user: ImageUser,
        versions: &BTreeMap<String, String>,
        push: Option<&str>,
    ) -> Result<TaskImageReference, EngineError> {
        let opened = self.opened()?;
        let docker = opened.docker.as_ref();
        let base = &image.base.reference;
        if pinned_digest(base).is_none() {
            // The build uses the local copy of the tag: bring it to what the
            // registry has now.
            self.say(format!("Pulling the base image {base}"));
            match docker.pull_image(base) {
                Ok(()) => {}
                Err(DockerError::Cancelled) => return Err(EngineError::Cancelled),
                Err(error) => self.say(format!(
                    "Warning: cannot pull the base image {base}, a local copy is used: {}",
                    problem(&error)
                )),
            }
        }
        let hash = definition_hash(image);
        let id = uuid::Uuid::new_v4().simple().to_string();
        // Each build has a tag of its own: a later one that took it would
        // leave the image of a kept version without a name, and a registry
        // may remove such an image.
        let name = image_name(key, &hash, &id);
        let tag = match push {
            Some(prefix) => format!("{prefix}/{name}"),
            None => name,
        };
        let labels = BTreeMap::from([
            (MANAGED_LABEL.to_string(), "true".to_string()),
            (DEFINITION_LABEL.to_string(), hash),
            (BUILT_AT_LABEL.to_string(), Utc::now().to_rfc3339()),
            (INSTANCE_LABEL.to_string(), self.work.instance.to_string()),
        ]);
        self.say(format!(
            "Building the image of {key} with {}",
            opened.engine.as_str()
        ));
        let context = self.work.scratch.join(id);
        let built = task_image::build(
            docker,
            &context,
            image,
            user.into(),
            versions,
            tag.clone(),
            labels,
        )
        .map_err(EngineError::Failed)?;
        let Some(prefix) = push else {
            let daemon_id = opened.daemon_id.clone();
            let daemon_id = daemon_id.expect("an image without a push is for this engine");
            return Ok(TaskImageReference::Local {
                id: built.id,
                daemon_id,
            });
        };
        self.say(format!("Pushing {tag}"));
        match docker.push_image(&tag) {
            Ok(reference) => Ok(TaskImageReference::Registry { reference }),
            Err(DockerError::Cancelled) => Err(EngineError::Cancelled),
            Err(error) => Err(EngineError::Failed(format!(
                "cannot push {tag}: {}\nIf the registry refused the access, log in to {} with \
                 `{} login` and approve again",
                problem(&error),
                prefix.split('/').next().unwrap_or(prefix),
                opened.engine.as_str()
            ))),
        }
    }
}

fn unread(component: &str, why: &str) -> String {
    format!("the version of the component '{component}' cannot be read: {why}")
}

/// The digest in `reference`, when it names one: such a base cannot move.
fn pinned_digest(reference: &str) -> Option<String> {
    let parsed = ImageReference::parse(reference).ok()?;
    parsed.digest.map(|digest| digest.to_string())
}

/// The first digits of a digest, enough for a person and for the key of a
/// skipped version.
fn short_digest(digest: &str) -> &str {
    digest.get(.."sha256:".len() + 12).unwrap_or(digest)
}

fn ready_image(base: &str, digest: &str) -> Result<TaskImageReference, EngineError> {
    let parsed = ImageReference::parse(base)
        .map_err(|error| EngineError::Failed(format!("the base image {base}: {error}")))?;
    Ok(TaskImageReference::Registry {
        reference: match parsed.digest {
            Some(_) => base.to_string(),
            None => format!("{}@{digest}", parsed.repository),
        },
    })
}

/// `text` as a registry prefix: a lower-case registry and path without
/// credentials, which makes an image reference with the name of each runtime kind.
fn registry_prefix(text: &str) -> Result<String, EngineError> {
    let prefix = text.trim().trim_end_matches('/');
    // Not the text itself: it can hold a password.
    if let Some(problem) = reference_credentials_problem(prefix) {
        return Err(EngineError::Failed(format!(
            "client.image.registry: {problem}"
        )));
    }
    let is_reference = RuntimeKind::ALL.into_iter().all(|kind| {
        ImageReference::parse(&format!("{prefix}/{}:probe", repository_name(kind))).is_ok()
    });
    if prefix.is_empty() || prefix != prefix.to_lowercase() || !is_reference {
        return Err(EngineError::Failed(format!(
            "client.image.registry: '{prefix}' is not a registry and a path in lower case, for \
             example registry.example/team"
        )));
    }
    Ok(prefix.to_string())
}

/// What went wrong, with the setting of the client that helps. The text of
/// [`DockerError`] names that of the controller.
fn problem(error: &DockerError) -> String {
    match error {
        DockerError::NotInstalled(program) => {
            format!("the command `{program}` is not installed or not on PATH")
        }
        DockerError::Rootless => "the Docker daemon runs rootless, which Narsor does not support; \
                                  use rootful Docker, or Podman with client.image.engine: podman"
            .to_string(),
        DockerError::PodmanShim => {
            "the `docker` command is Podman; set client.image.engine: podman".to_string()
        }
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tag_tests {
    use super::*;

    #[test]
    fn the_tag_names_the_origin_and_not_the_kind() {
        let hash = "a".repeat(64);
        let id = "b".repeat(32);
        let hash12 = "a".repeat(12);
        let id12 = "b".repeat(12);
        for kind in [RuntimeKind::Runner, RuntimeKind::Automation] {
            let owner = image_name(&RuntimeKey::owner(kind), &hash, &id);
            assert_eq!(
                owner,
                format!("{}:local-{hash12}-{id12}", repository_name(kind))
            );
            let tag = owner.split_once(':').unwrap().1;
            assert!(!tag.contains("runner-") && !tag.contains("automation-"));
            let set = image_name(&RuntimeKey::of_set("team", kind), &hash, &id);
            assert_eq!(
                set,
                format!("{}:team-{hash12}-{id12}", repository_name(kind))
            );
        }
    }
}
