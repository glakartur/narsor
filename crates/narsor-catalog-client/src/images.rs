//! What the approval needs from a container engine, and when it needs it.
//!
//! The approval decides which runtime needs a new image; an [`ImageEngine`]
//! reads the versions, builds and pushes. This crate calls it on a thread
//! where it may block, and only with components whose scripts the owner agreed
//! to run on this computer.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::Arc;

use narsor_docker::task_image::{
    definition_hash, published_record, record_secrets, script_hash, BuiltTaskImage,
};
use narsor_model::domain::runtime_catalog::RuntimeDefinition;
use narsor_protocol::controller::{
    ImageCapability, InstanceId, RuntimeKind, TaskImageRecord, TaskImageReference,
};

/// Reads versions, builds and pushes the images of the runtimes.
///
/// Both calls block. They check [`Work::cancel`] while they wait and return
/// [`EngineError::Cancelled`] only after every process they started has ended.
pub trait ImageEngine: Send + Sync {
    /// Compares each runtime with its approved record: new versions of its
    /// tools and of its base. It builds nothing.
    fn upstream(&self, work: &Work<'_>) -> Result<BTreeMap<RuntimeKind, Upstream>, EngineError>;

    /// Makes an image for each runtime and pushes it when the target needs a
    /// registry. The result has a record for every runtime of `work`.
    fn build(&self, work: &Work<'_>) -> Result<Built, EngineError>;
}

/// What an engine works on.
pub struct Work<'a> {
    pub instance: &'a InstanceId,
    /// The staged catalogue. Nothing else may be read for a build.
    pub catalogue: &'a Path,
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
    pub images: BTreeMap<RuntimeKind, TaskImageRecord>,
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

/// Stops an approval until its version is sent.
#[derive(Debug, Clone, Default)]
pub struct CancelToken(Arc<AtomicU8>);

impl CancelToken {
    const OPEN: u8 = 0;
    const CANCELLED: u8 = 1;
    const SEALED: u8 = 2;

    /// Asks the work to stop. `false`: it is too late, the send has started.
    pub fn cancel(&self) -> bool {
        self.leave_open(Self::CANCELLED) != Self::SEALED
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::SeqCst) == Self::CANCELLED
    }

    /// Ends the time in which a cancel is possible. `false`: it was cancelled.
    pub(crate) fn seal(&self) -> bool {
        self.leave_open(Self::SEALED) != Self::CANCELLED
    }

    fn leave_open(&self, next: u8) -> u8 {
        match self
            .0
            .compare_exchange(Self::OPEN, next, Ordering::SeqCst, Ordering::SeqCst)
        {
            Ok(_) => next,
            Err(found) => found,
        }
    }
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
        return Some(ImageNeed::Keep(Box::new(record.clone())));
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
    Some(ImageNeed::Keep(Box::new(record)))
}

fn without_scripts() -> narsor_model::domain::TaskImageComponent {
    narsor_model::domain::TaskImageComponent {
        name: String::new(),
        install: None,
        version: None,
        secrets: Vec::new(),
        home: Vec::new(),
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
