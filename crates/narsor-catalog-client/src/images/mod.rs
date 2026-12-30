//! What the approval needs from a container engine, and when it needs it.
//!
//! The approval decides which runtime needs a new image; an [`ImageEngine`]
//! reads the versions, builds and pushes. This crate calls it on a thread
//! where it may block, and only with components whose scripts the owner agreed
//! to run on this computer.
//!
//! [`LocalEngine`] is the real one: Docker or Podman of this computer.

mod local;

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use narsor_docker::task_image::{
    definition_hash, is_ready_image, published_record, record_secrets, script_hash, BuiltTaskImage,
};
use narsor_model::domain::runtime_catalog::RuntimeDefinition;
use narsor_protocol::controller::{
    ImageCapability, InstanceId, RuntimeKey, RuntimeKind, TaskImageRecord, TaskImageReference,
};
pub use narsor_shared::cancel::CancelToken;

pub use local::{Connect, EngineSettings, LocalEngine};

/// The repository name of a runner image, below the registry prefix when it
/// is pushed.
const RUNNER_IMAGE_NAME: &str = "narsor-runner-image";
/// The repository name of an automation image.
const AUTOMATION_IMAGE_NAME: &str = "narsor-automation-image";

/// The repository name of the images of a runtime kind. A set's runtime goes
/// to the repository of its kind.
pub(crate) fn repository_name(kind: RuntimeKind) -> &'static str {
    match kind {
        RuntimeKind::Runner => RUNNER_IMAGE_NAME,
        RuntimeKind::Automation => AUTOMATION_IMAGE_NAME,
    }
}

/// The repository name of a registry reference: the last path segment,
/// without the tag and the digest.
fn reference_repository(reference: &str) -> &str {
    let without_digest = reference.split('@').next().unwrap_or(reference);
    let last = without_digest.rsplit('/').next().unwrap_or(without_digest);
    last.split(':').next().unwrap_or(last)
}

/// Reads versions, builds and pushes the images of the runtimes.
///
/// All calls block. The two with a [`Work`] check [`Work::cancel`] while they wait and return
/// [`EngineError::Cancelled`] only after every process they started has ended.
pub trait ImageEngine: Send + Sync {
    /// Whether the image of `record` is a local one that is certainly not in
    /// the engine of this computer that it was built in. An engine that does
    /// not answer, or is not the one of the image, says `false`.
    fn is_gone(&self, record: &TaskImageRecord, cancel: &CancelToken) -> bool;

    /// Compares each runtime with its approved record: new versions of its
    /// tools and of its base. It builds nothing.
    fn upstream(&self, work: &Work<'_>) -> Result<BTreeMap<RuntimeKey, Upstream>, EngineError>;

    /// Makes an image for each runtime and pushes it when the target needs a
    /// registry. The result has a record for every runtime of `work`.
    fn build(&self, work: &Work<'_>) -> Result<Built, EngineError>;
}

/// What an engine works on.
pub struct Work<'a> {
    pub instance: &'a InstanceId,
    /// The staged catalogue. Nothing else may be read for a build.
    pub catalogue: &'a Path,
    /// An empty private directory for the files of a build. It is removed
    /// after the work or, when the program was killed, at its next start.
    pub scratch: &'a Path,
    /// What the controller of the instance can run; never
    /// [`ImageCapability::None`] or [`ImageCapability::Unrecognized`].
    pub target: &'a ImageCapability,
    pub runtimes: Vec<RuntimeWork>,
    /// The components whose `version` and `install` scripts may run here. A
    /// script of any other one must not run. For a build these are all
    /// components of its runtimes that have one.
    pub may_run: BTreeSet<String>,
    /// Where images of this instance were pushed last.
    pub registry_prefix: Option<String>,
    /// Stops the work until the version is sent.
    pub cancel: CancelToken,
    /// Takes the output, line by line.
    pub output: &'a (dyn Fn(&str) + Sync),
}

/// One runtime of a [`Work`].
#[derive(Debug, Clone)]
pub struct RuntimeWork {
    pub definition: RuntimeDefinition,
    /// The record of the active version.
    pub approved: Option<TaskImageRecord>,
}

/// New versions for one runtime.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Upstream {
    /// One line for each new version, for the owner. Empty: nothing is new.
    pub changes: Vec<String>,
    /// Why a version could not be read.
    pub unread: Vec<String>,
}

/// The result of a build.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Built {
    pub images: BTreeMap<RuntimeKey, TaskImageRecord>,
    /// The registry prefix that was used, to use it again.
    pub registry_prefix: Option<String>,
}

/// Why an engine gave no result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EngineError {
    /// [`Work::cancel`] was set.
    Cancelled,
    Failed(String),
}

/// What the image of one runtime needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ImageNeed {
    /// The approved image stays, with this record. The record is new when the
    /// definition changed only in what is not in the image, such as a secret.
    Keep(Box<TaskImageRecord>),
    /// A new image, and why.
    Build(&'static str),
}

/// What `definition` needs, when `approved` is the record of the active
/// version. `None`: the controller runs no images.
pub(crate) fn need(
    definition: &RuntimeDefinition,
    approved: Option<&TaskImageRecord>,
    target: &ImageCapability,
) -> Option<ImageNeed> {
    let user = target.image_user()?;
    let Some(record) = approved else {
        return Some(ImageNeed::Build("the active version has no image for it"));
    };
    let runs_there = match (&record.image, target) {
        (TaskImageReference::Registry { .. }, _) => true,
        (
            TaskImageReference::Local { daemon_id, .. },
            ImageCapability::Docker {
                daemon_id: present, ..
            },
        ) => daemon_id == present,
        _ => false,
    };
    if !runs_there {
        return Some(ImageNeed::Build(
            "the controller of the instance cannot run the present image",
        ));
    }
    if record.user != user {
        return Some(ImageNeed::Build("the tasks run as another user now"));
    }
    let image = &definition.image;
    if record.base.reference != image.base.reference {
        return Some(ImageNeed::Build("the base image changed"));
    }
    if record.definition_hash == definition_hash(image) {
        return Some(keep(definition, record.clone()));
    }
    let without_scripts = script_hash(&without_scripts());
    let built = record
        .components
        .iter()
        .filter(|component| component.script_hash != without_scripts)
        .map(|component| (component.name.as_str(), component.script_hash.clone()));
    let wanted = image
        .components
        .iter()
        .filter(|component| component.install.is_some() || component.version.is_some())
        .map(|component| (component.name.as_str(), script_hash(component)));
    if !built.eq(wanted) {
        return Some(ImageNeed::Build("the components or their scripts changed"));
    }
    let versions = record
        .components
        .iter()
        .filter_map(|component| Some((component.name.clone(), component.version.clone()?)))
        .collect();
    let record = published_record(
        image,
        BuiltTaskImage {
            image: record.image.clone(),
            user: record.user,
            base_digest: record.base.digest.clone(),
            versions,
        },
    );
    Some(keep(definition, record))
}

/// Keeps `record`, unless its image was pushed to a repository that is not
/// the one of the runtime's kind (an image approved before each kind had its
/// own repository). A ready image is its base and is in no Narsor repository.
fn keep(definition: &RuntimeDefinition, record: TaskImageRecord) -> ImageNeed {
    if let TaskImageReference::Registry { reference } = &record.image {
        if !is_ready_image(&definition.image)
            && reference_repository(reference) != repository_name(definition.key.kind())
        {
            return ImageNeed::Build("the image is in an old repository");
        }
    }
    ImageNeed::Keep(Box::new(record))
}

fn without_scripts() -> narsor_model::domain::TaskImageComponent {
    narsor_model::domain::TaskImageComponent {
        name: String::new(),
        install: None,
        version: None,
        secrets: Vec::new(),
    }
}

/// Why `record` is not one for `definition` on `target`, if it is not: the
/// result of a build is checked before it is sent.
pub(crate) fn record_problem(
    definition: &RuntimeDefinition,
    record: &TaskImageRecord,
    target: &ImageCapability,
) -> Option<&'static str> {
    if record.definition_hash != definition_hash(&definition.image) {
        return Some("the built image has another definition than the approved one");
    }
    let secrets = definition.image.components.iter().map(record_secrets);
    if !record
        .components
        .iter()
        .map(|component| component.secrets.clone())
        .eq(secrets)
    {
        return Some("the built image has other secrets than the approved ones");
    }
    match need(definition, Some(record), target) {
        Some(ImageNeed::Build(reason)) => Some(reason),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use narsor_protocol::controller::{ImageUser, RuntimeKind};

    use super::*;

    const USER: ImageUser = ImageUser {
        uid: 1000,
        gid: 1000,
    };

    fn base() -> String {
        format!("debian:trixie-slim@sha256:{}", "d".repeat(64))
    }

    /// A runtime that installs a component, or a ready one that runs its
    /// base as it is.
    fn definition(key: RuntimeKey, installs: bool) -> RuntimeDefinition {
        let components = installs
            .then(|| narsor_model::domain::TaskImageComponent {
                name: "git".into(),
                install: Some("apt-get install -y git".into()),
                version: None,
                secrets: Vec::new(),
            })
            .into_iter()
            .collect();
        RuntimeDefinition {
            key,
            image: narsor_model::domain::TaskImage {
                base: narsor_model::domain::ImageSpec::pinned(base()),
                components,
                secrets: Vec::new(),
            },
            start: Vec::new(),
        }
    }

    fn approved(definition: &RuntimeDefinition, image: TaskImageReference) -> TaskImageRecord {
        published_record(
            &definition.image,
            BuiltTaskImage {
                image,
                user: USER,
                base_digest: None,
                versions: BTreeMap::new(),
            },
        )
    }

    fn registry(repository: &str) -> TaskImageReference {
        TaskImageReference::Registry {
            reference: format!("r.example/team/{repository}@sha256:{}", "a".repeat(64)),
        }
    }

    #[test]
    fn a_kept_registry_image_outside_the_repository_of_its_kind_is_built_again() {
        let kubernetes = ImageCapability::Registry { user: USER };
        let docker = ImageCapability::Docker {
            daemon_id: "daemon".into(),
            user: USER,
        };
        let local = TaskImageReference::Local {
            id: format!("sha256:{}", "e".repeat(64)),
            daemon_id: "daemon".into(),
        };
        let set_automation = RuntimeKey::of_set("wruw", RuntimeKind::Automation);
        let cases = [
            (
                "set automation in the old task repository",
                set_automation.clone(),
                true,
                registry("narsor-task-image"),
                &kubernetes,
                false,
            ),
            (
                "owner runner in the old task repository",
                RuntimeKey::owner(RuntimeKind::Runner),
                true,
                registry("narsor-task-image"),
                &kubernetes,
                false,
            ),
            (
                "automation in the runner repository",
                RuntimeKey::owner(RuntimeKind::Automation),
                true,
                registry("narsor-runner-image"),
                &kubernetes,
                false,
            ),
            (
                "set automation in its repository",
                set_automation.clone(),
                true,
                registry("narsor-automation-image:automation-x"),
                &kubernetes,
                true,
            ),
            (
                "runner in its repository",
                RuntimeKey::owner(RuntimeKind::Runner),
                true,
                registry("narsor-runner-image"),
                &kubernetes,
                true,
            ),
            (
                "a local image",
                set_automation.clone(),
                true,
                local,
                &docker,
                true,
            ),
            (
                "a ready image is its base, in no Narsor repository",
                set_automation,
                false,
                TaskImageReference::Registry { reference: base() },
                &kubernetes,
                true,
            ),
        ];
        for (case, key, installs, image, target, kept) in cases {
            let definition = definition(key, installs);
            let record = approved(&definition, image);
            let need = need(&definition, Some(&record), target);
            assert_eq!(
                matches!(need, Some(ImageNeed::Keep(_))),
                kept,
                "{case}: {need:?}"
            );
        }
    }
}
